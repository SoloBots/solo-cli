//! `solo core`: build the solo-core robot software and deploy it to a robot.
//!
//! What to build and which files to copy is read from `robot/deploy.toml` in the
//! solo-core checkout, so it always matches the branch that is checked out.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};

use crate::commands::robot::{ConnectArgs, Login, describe, install, runtime};
use crate::config::Config;
use crate::interrupt;
use crate::repos;
use crate::robot::manifest::{Build, DEPLOY_PATH, FileCopy, Manifest};
use crate::robot::ssh::quote;

const CORE_REPO: &str = "solo-core";

#[derive(Subcommand, Debug, Clone)]
pub enum CoreCommand {
    /// Show where solo-core is checked out and its git state
    Status,
    /// Cross compile solo-core for the robot, as robot/deploy.toml says
    Build,
    /// Build solo-core for the robot and copy it to a robot
    Deploy(DeployArgs),
}

#[derive(Args, Debug, Clone)]
#[command(after_help = "\
What is built and which files are copied is listed in robot/deploy.toml in your
solo-core checkout. Building needs the robot's Rust target once:
`rustup target add aarch64-unknown-linux-musl` (solo does this for you if rustup is
installed).

Deploying copies files and does not start or restart the program on the robot.

--player (and --team) give the robot its number: they write the file that the
[player] table of robot/deploy.toml names, e.g. config/private/player.toml. Without
them the number on the robot stays as it is.

The password is asked for once. Set SOLO_ROBOT_PASSWORD to skip the prompt in scripts.")]
pub struct DeployArgs {
    #[command(flatten)]
    pub connect: ConnectArgs,

    /// Copy the last build instead of building first
    #[arg(long)]
    pub no_build: bool,

    /// Build and show what would be copied, without connecting to the robot
    #[arg(long)]
    pub dry_run: bool,

    /// Player number of this robot (1 to 20), written to the robot's config
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=20))]
    pub player: Option<u8>,

    /// Team number, written to the robot's config together with --player
    #[arg(long, requires = "player")]
    pub team: Option<u8>,
}

pub fn run(command: CoreCommand) -> Result<()> {
    match command {
        CoreCommand::Status => status()?,
        CoreCommand::Build => {
            let config = Config::load()?;
            let core = config.require_repo(CORE_REPO)?;
            show_checkout(core);
            let build = build(core)?;
            println!(
                "\n✅ Built {} for {}.",
                build.binaries.join(", "),
                build.target
            );
        }
        CoreCommand::Deploy(args) => deploy(&args)?,
    }
    Ok(())
}

fn status() -> Result<()> {
    let config = Config::load()?;
    let path = config.require_repo(CORE_REPO)?;

    println!("📁 {CORE_REPO}: {}", path.display());
    let branch = repos::git_output(path, &["status", "--short", "--branch"])?;
    println!("🔀 {branch}");

    if repos::git_succeeds(path, &["rev-parse", "--verify", "--quiet", "HEAD"])? {
        let last_commit = repos::git_output(path, &["log", "-1", "--format=%h %s (%cr)"])?;
        println!("📝 Last commit: {last_commit}");
    } else {
        println!("📝 No commits yet");
    }
    Ok(())
}

fn show_checkout(core: &Path) {
    let branch = repos::git_output(core, &["rev-parse", "--abbrev-ref", "HEAD"])
        .unwrap_or_else(|_| "unknown branch".to_owned());
    println!("📁 Using {DEPLOY_PATH} from {} ({branch})", core.display());
}

/// Builds solo-core for the robot: cargo build, then the extra commands.
fn build(core: &Path) -> Result<Build> {
    let build = Manifest::load_build(core, DEPLOY_PATH)?;
    ensure!(
        !build.binaries.is_empty(),
        "{DEPLOY_PATH} lists no binaries to build"
    );
    add_rust_target(core, &build.target)?;

    let mut cargo = vec!["build", "--release", "--target", &build.target];
    for binary in &build.binaries {
        cargo.extend(["--bin", binary.as_str()]);
    }
    run_local(core, "cargo", &cargo)?;

    for command in &build.commands {
        let words = shlex::split(command)
            .filter(|words| !words.is_empty())
            .with_context(|| format!("invalid command `{command}` in {DEPLOY_PATH}"))?;
        let args: Vec<&str> = words[1..].iter().map(String::as_str).collect();
        run_local(core, &words[0], &args)?;
    }
    Ok(build)
}

/// Installs the robot's Rust target with rustup if it is missing. Without rustup,
/// cargo explains a missing target itself.
fn add_rust_target(core: &Path, target: &str) -> Result<()> {
    if which::which("rustup").is_err() {
        return Ok(());
    }
    if interrupt::pressed() {
        bail!("interrupted");
    }
    // Run in solo-core, so a toolchain override there is respected.
    let installed = Command::new("rustup")
        .args(["target", "list", "--installed"])
        .current_dir(core)
        .output()
        .context("could not run rustup")?;
    if interrupt::pressed() {
        bail!("interrupted");
    }
    if !installed.status.success() {
        return Ok(());
    }
    if String::from_utf8_lossy(&installed.stdout)
        .lines()
        .any(|line| line.trim() == target)
    {
        return Ok(());
    }
    println!("📦 The Rust target {target} is missing, installing it once");
    run_local(core, "rustup", &["target", "add", target])
}

/// Runs a program in `dir` with its output shown, and fails if it fails.
fn run_local(dir: &Path, program: &str, args: &[&str]) -> Result<()> {
    let shown = std::iter::once(program)
        .chain(args.iter().copied())
        .collect::<Vec<_>>()
        .join(" ");
    if interrupt::pressed() {
        bail!("interrupted");
    }
    println!("🔨 {shown}");
    // Ctrl+C reaches the child too, since it shares the terminal, so it stops by itself.
    let status = Command::new(program)
        .args(args)
        .current_dir(dir)
        .status()
        .with_context(|| format!("could not start `{program}`. Is it installed?"))?;
    if interrupt::pressed() {
        bail!("interrupted");
    }
    ensure!(status.success(), "`{shown}` failed ({status})");
    Ok(())
}

fn deploy(args: &DeployArgs) -> Result<()> {
    let config = Config::load()?;
    let core = config.require_repo(CORE_REPO)?;
    show_checkout(core);

    let build = if args.no_build {
        Manifest::load_build(core, DEPLOY_PATH)?
    } else {
        build(core)?
    };
    let manifest = Manifest::load_from(core, DEPLOY_PATH).with_context(|| {
        if args.no_build {
            "run `solo core build` first, or deploy without --no-build"
        } else {
            "the build did not make every file listed"
        }
    })?;
    let mut manifest = manifest;
    // Keeps the player file on this machine until it is copied.
    let player_dir = tempfile::tempdir().context("could not create a temporary folder")?;
    if let Some(player) = args.player {
        manifest.files.push(player_file(
            &manifest,
            player_dir.path(),
            player,
            args.team,
        )?);
    }
    let program = program_file(&manifest, &build);

    if args.dry_run {
        println!("\nWould copy {} file(s):", manifest.files.len());
        for file in &manifest.files {
            println!("  {}", describe(file));
        }
        for command in &manifest.after {
            println!("  then run (as root): {command}");
        }
        return Ok(());
    }

    let login = Login::ask(&args.connect, manifest.needs_root())?;
    runtime()?.block_on(async {
        // `install` handles Ctrl+C itself, so it can clean up on the robot.
        install(&login, &manifest).await?;
        if let Some(program) = program {
            interrupt::cancellable(async {
                report_running(&login, program).await;
                Ok(())
            })
            .await?;
        }
        Ok(())
    })
}

/// The file with the robot's player number, written to `dir` and copied to where the
/// `[player]` table of robot/deploy.toml says.
fn player_file(manifest: &Manifest, dir: &Path, player: u8, team: Option<u8>) -> Result<FileCopy> {
    let target = manifest
        .player
        .as_ref()
        .with_context(|| {
            format!(
                "{DEPLOY_PATH} has no [player] table, so this solo-core version cannot \
                 take a player number"
            )
        })?
        .target
        .clone();
    let mut text = String::from("# Written by `solo core deploy`.\n");
    if let Some(team) = team {
        text += &format!("team_number = {team}\n");
    }
    text += &format!("player_number = {player}\n");
    let source = dir.join("player.toml");
    std::fs::write(&source, text).context("could not write the player file")?;
    let shown = match team {
        Some(team) => format!("--player {player} --team {team}"),
        None => format!("--player {player}"),
    };
    Ok(FileCopy {
        source,
        display_source: format!("({shown})"),
        target,
        mode: 0o644,
        root: false,
    })
}

/// The copied file that is the (first) robot program, found by its build output path.
fn program_file<'a>(manifest: &'a Manifest, build: &Build) -> Option<&'a FileCopy> {
    let built = |file: &FileCopy| {
        build.binaries.iter().any(|binary| {
            file.display_source
                .ends_with(&format!("{}/release/{binary}", build.target))
        })
    };
    manifest.files.iter().find(|file| built(file))
}

/// Tells whether the old build still runs, because deploying does not restart it.
async fn report_running(login: &Login, program: &FileCopy) {
    let (folder, name) = program
        .target
        .rsplit_once('/')
        .unwrap_or(("", program.target.as_str()));
    let folder = if folder.is_empty() { "/" } else { folder };
    let running = async {
        let session = login.connect().await?;
        let output = session
            .exec(&format!("pgrep -x {}", quote(name)), None)
            .await?;
        let _ = session.close().await;
        anyhow::Ok(output)
    }
    .await;

    // pgrep exits with 1 when nothing matches and above 1 when it failed.
    match running {
        Ok(output) if output.success() => {
            let pids = output
                .stdout
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(", ");
            println!(
                "⚠️  {name} is already running on {} (pid {pids}) with the old build. \
                 Restart it to use the new one.",
                login.host
            );
        }
        Ok(output) if output.status == 1 => {
            println!("▶️  Start it on the robot with: cd {folder} && ./{name}")
        }
        Ok(output) => println!(
            "❔ Could not check whether {name} is running (pgrep exit status {}): {}",
            output.status,
            output.stderr.trim()
        ),
        Err(err) => println!("❔ Could not check whether {name} is running: {err:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn finds_the_program_among_the_copied_files() {
        let repo = tempfile::tempdir().unwrap();
        let release = repo
            .path()
            .join("target/aarch64-unknown-linux-musl/release");
        fs::create_dir_all(&release).unwrap();
        fs::write(release.join("solo"), "elf").unwrap();
        fs::create_dir_all(repo.path().join("behavior")).unwrap();
        fs::write(repo.path().join("behavior/behavior.ybc"), "ybc").unwrap();
        let manifest = Manifest::parse(
            r#"
            version = 1
            [build]
            target = "aarch64-unknown-linux-musl"
            binaries = ["solo"]

            [[files]]
            source = "behavior/behavior.ybc"
            target = "/home/booster/solo/behavior/behavior.ybc"

            [[files]]
            source = "target/aarch64-unknown-linux-musl/release/solo"
            target = "/home/booster/solo/solo"
            mode = "755"
            "#,
            repo.path(),
        )
        .unwrap();
        let build = Build {
            target: "aarch64-unknown-linux-musl".into(),
            binaries: vec!["solo".into()],
            commands: vec![],
        };
        let program = program_file(&manifest, &build).unwrap();
        assert_eq!(program.target, "/home/booster/solo/solo");
    }

    #[test]
    fn writes_the_player_number_where_deploy_toml_says() {
        let repo = tempfile::tempdir().unwrap();
        let manifest = Manifest::parse(
            r#"
            version = 1
            [player]
            target = "/home/booster/solo/config/private/player.toml"
            "#,
            repo.path(),
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = player_file(&manifest, dir.path(), 3, Some(4)).unwrap();
        assert_eq!(file.target, "/home/booster/solo/config/private/player.toml");
        let text = fs::read_to_string(&file.source).unwrap();
        assert!(text.contains("player_number = 3\n"), "{text}");
        assert!(text.contains("team_number = 4\n"), "{text}");

        let text = fs::read_to_string(player_file(&manifest, dir.path(), 1, None).unwrap().source)
            .unwrap();
        assert!(!text.contains("team_number"), "{text}");

        let without = Manifest::parse("version = 1", repo.path()).unwrap();
        assert!(player_file(&without, dir.path(), 3, None).is_err());
    }
}
