//! `solo robot`: set up and inspect robots over SSH.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};

use crate::config::Config;
use crate::interrupt;
use crate::repos;
use crate::robot::files::FileCopy;
use crate::robot::init_manifest::{self, InitManifest};
use crate::robot::ssh::{Auth, Session, quote};
use crate::ui;

const CORE_REPO: &str = "solo-core";
/// Environment variable read instead of prompting for the robot password.
pub const PASSWORD_ENV: &str = "SOLO_ROBOT_PASSWORD";

#[derive(Subcommand, Debug, Clone)]
pub enum RobotCommand {
    /// Copy the files listed in solo-core's config/init/init_manifest.toml to a robot
    Init(InitArgs),
    /// Check which of those files are present on a robot
    Check(ConnectArgs),
}

#[derive(Args, Debug, Clone)]
pub struct ConnectArgs {
    /// Robot IP address or hostname (asked for if omitted)
    #[arg(short = 'H', long)]
    pub host: Option<String>,

    /// SSH user on the robot
    #[arg(short, long, default_value = "booster")]
    pub user: String,

    /// SSH port
    #[arg(short, long, default_value_t = 22)]
    pub port: u16,

    /// Log in with this private key instead of a password
    #[arg(short, long, value_name = "FILE")]
    pub identity: Option<PathBuf>,
}

#[derive(Args, Debug, Clone)]
#[command(after_help = "\
The files to copy are listed in config/init/init_manifest.toml in your solo-core
checkout, so
they always match the branch you have checked out. Run `solo init` first if
solo-core is not set up yet.

The password is asked for once and also used for sudo. Set SOLO_ROBOT_PASSWORD
to skip the prompt in scripts.")]
pub struct InitArgs {
    #[command(flatten)]
    pub connect: ConnectArgs,

    /// Show what would be copied without connecting to the robot
    #[arg(long)]
    pub dry_run: bool,
}

pub fn run(command: RobotCommand) -> Result<()> {
    match command {
        RobotCommand::Init(args) => init_booster_k1(&args),
        RobotCommand::Check(args) => check(&args),
    }
}

fn load_manifest() -> Result<InitManifest> {
    let config = Config::load()?;
    let core = config.require_repo(CORE_REPO)?;
    let branch = repos::git_output(core, &["rev-parse", "--abbrev-ref", "HEAD"])
        .unwrap_or_else(|_| "unknown branch".to_owned());
    println!(
        "📁 Using {} from {} ({branch})",
        init_manifest::PATH,
        core.display()
    );
    InitManifest::load(core)
}

/// `solo robot init`: sets up a Booster K1 with the files of the init manifest.
fn init_booster_k1(args: &InitArgs) -> Result<()> {
    let manifest = load_manifest()?;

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

    let login = Login::ask(&args.connect, needs_root(&manifest.files, &manifest.after))?;
    runtime()?.block_on(copy_files(&login, &manifest.files, &manifest.after))
}

fn check(args: &ConnectArgs) -> Result<()> {
    let manifest = load_manifest()?;
    let login = Login::ask(args, false)?;
    let missing = runtime()?.block_on(interrupt::cancellable(find_missing(&login, &manifest)))?;

    for file in &manifest.files {
        if missing.contains(&file.target) {
            println!("  ❌ {}", file.target);
        } else {
            println!("  ✅ {}", file.target);
        }
    }
    if !missing.is_empty() {
        bail!(
            "{} of {} file(s) missing. Run `solo robot init` to copy them.",
            missing.len(),
            manifest.files.len()
        );
    }
    println!("\nAll {} file(s) present.", manifest.files.len());
    Ok(())
}

pub(crate) fn describe(file: &FileCopy) -> String {
    let root = if file.root { "  (root)" } else { "" };
    format!(
        "{} → {}  [{:o}]{root}",
        file.display_source, file.target, file.mode
    )
}

pub(crate) fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("failed to start the async runtime")
}

/// Everything needed to log in to a robot, gathered before connecting.
pub(crate) struct Login {
    pub host: String,
    port: u16,
    user: String,
    auth: Auth,
    /// Password for sudo, when root access is needed.
    sudo_password: Option<String>,
}

impl Login {
    pub fn ask(args: &ConnectArgs, needs_root: bool) -> Result<Self> {
        let host = match &args.host {
            Some(host) => host.clone(),
            None if ui::is_interactive() => {
                ui::input("Robot IP or hostname").context("no robot address given")?
            }
            None => bail!("no robot address given, pass --host"),
        };

        let env_password = std::env::var(PASSWORD_ENV).ok().filter(|p| !p.is_empty());
        let ask_password = |prompt: &str| -> Result<String> {
            if let Some(password) = &env_password {
                return Ok(password.clone());
            }
            if !ui::is_interactive() {
                bail!("no password available, set {PASSWORD_ENV}");
            }
            ui::password(prompt).context("no password given")
        };

        let (auth, sudo_password) = match &args.identity {
            Some(path) => {
                let sudo = if needs_root && args.user != "root" {
                    Some(ask_password(&format!("sudo password for {}", args.user))?)
                } else {
                    None
                };
                let auth = Auth::Key {
                    path: path.clone(),
                    passphrase: None,
                };
                (auth, sudo)
            }
            None => {
                let password = ask_password(&format!("Password for {}@{host}", args.user))?;
                (Auth::Password(password.clone()), Some(password))
            }
        };

        Ok(Self {
            host,
            port: args.port,
            user: args.user.clone(),
            auth,
            sudo_password,
        })
    }

    pub async fn connect(&self) -> Result<Session> {
        println!("🔌 Connecting to {}@{}:{}", self.user, self.host, self.port);
        Session::connect(&self.host, self.port, &self.user, &self.auth).await
    }
}

/// Whether copying `files` and running `after` needs root on the robot.
pub(crate) fn needs_root(files: &[FileCopy], after: &[String]) -> bool {
    !after.is_empty() || files.iter().any(|file| file.root)
}

/// Copies `files` to the robot, then runs the `after` commands as root.
///
/// Handles Ctrl+C itself, so don't wrap it in [`interrupt::cancellable`]: a cancelled
/// upload still removes its staging folder from the robot.
pub(crate) async fn copy_files(login: &Login, files: &[FileCopy], after: &[String]) -> Result<()> {
    let session = interrupt::cancellable(login.connect()).await?;

    // Upload everything to a private staging folder first, then move files into place
    // with `install`, so a failed upload never leaves half-written files on the robot.
    let stage = interrupt::cancellable(async {
        Ok(session
            .exec("mktemp -d /tmp/solo-upload.XXXXXX", None)
            .await?
            .check("creating a staging folder on the robot")?
            .stdout
            .trim()
            .to_owned())
    })
    .await;
    let stage = match stage {
        Ok(stage) => stage,
        Err(err) => {
            let _ = session.close().await;
            return Err(err);
        }
    };

    let result =
        interrupt::cancellable(install_staged(&session, login, files, after, &stage)).await;
    // Clean up even when installing failed or was cancelled.
    let _ = session
        .exec(&format!("rm -rf {}", quote(&stage)), None)
        .await;
    let _ = session.close().await;
    result?;

    println!("\n✅ Copied {} file(s) to {}.", files.len(), login.host);
    Ok(())
}

async fn install_staged(
    session: &Session,
    login: &Login,
    files: &[FileCopy],
    after: &[String],
    stage: &str,
) -> Result<()> {
    println!("⬆️  Uploading {} file(s)", files.len());
    let mut user_script = Vec::new();
    let mut root_script = Vec::new();

    for (index, file) in files.iter().enumerate() {
        let contents = fs::read(&file.source)
            .with_context(|| format!("could not read {}", file.source.display()))?;
        let staged = format!("{stage}/{index}");
        session.write_file(&staged, &contents).await?;

        let line = format!(
            "install -D -m {:o} {} {}",
            file.mode,
            quote(&staged),
            quote(&file.target)
        );
        if file.root {
            root_script.push(line);
        } else {
            user_script.push(line);
        }
        println!("  {}", describe(file));
    }
    root_script.extend(after.iter().cloned());

    if !user_script.is_empty() {
        let script = format!("set -e\n{}", user_script.join("\n"));
        session
            .exec(&format!("sh -c {}", quote(&script)), None)
            .await?
            .check("installing files")?;
    }

    if !root_script.is_empty() {
        println!("🔐 Installing system files and running setup commands as root");
        let script = format!("set -e\n{}", root_script.join("\n"));
        let output = if login.user == "root" {
            session
                .exec(&format!("sh -c {}", quote(&script)), None)
                .await?
        } else {
            let password = login
                .sudo_password
                .as_deref()
                .context("a sudo password is needed for system files")?;
            session
                .exec(
                    &format!("sudo -S -p '' sh -c {}", quote(&script)),
                    Some(format!("{password}\n").as_bytes()),
                )
                .await?
        };
        output.check("installing system files with sudo")?;
    }
    Ok(())
}

/// Returns the targets that don't exist on the robot.
async fn find_missing(login: &Login, manifest: &InitManifest) -> Result<Vec<String>> {
    let session = login.connect().await?;
    let script: Vec<String> = manifest
        .files
        .iter()
        .map(|file| format!("[ -e {0} ] || echo {0}", quote(&file.target)))
        .collect();
    let output = session
        .exec(&format!("sh -c {}", quote(&script.join("\n"))), None)
        .await?
        .check("checking files")?;
    let _ = session.close().await;
    Ok(output.stdout.lines().map(str::to_owned).collect())
}
