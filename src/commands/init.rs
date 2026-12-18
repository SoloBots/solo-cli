//! `solo init`: first time setup of a development machine.
//!
//! 1. Checks that the programs solo relies on are installed.
//! 2. Clones every team repository into a workspace folder, and/or registers
//!    repositories that were cloned by hand.
//! 3. Saves the location of every repository to the solo config so other
//!    commands can find them.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use dialoguer::Select;

use crate::commands::config::print_repo_table;
use crate::config::Config;
use crate::repos::{self, Protocol, Repo};
use crate::ui::{self, folder_picker::FolderPicker};

#[derive(Args, Debug, Clone)]
#[command(after_help = "\
Examples:
  solo init                                   Interactive setup
  solo init --workspace ~/solobots            Clone everything into ~/solobots
  solo init --repo solo-core=~/code/solo-core Register a repository you cloned yourself
  solo init --workspace ~/solobots --repo solo-core=~/code/solo-core
                                              Use your own solo-core, clone the rest")]
pub struct InitArgs {
    /// Folder to clone the repositories into. Without it you pick one interactively.
    #[arg(short, long, value_name = "DIR")]
    pub workspace: Option<PathBuf>,

    /// Register a repository you already cloned instead of cloning it.
    /// Can be given several times.
    #[arg(long = "repo", value_name = "NAME=PATH", value_parser = parse_repo_arg)]
    pub repos: Vec<RepoArg>,

    /// Never clone anything, only register existing folders
    #[arg(long)]
    pub no_clone: bool,

    /// Clone over HTTPS instead of SSH
    #[arg(long)]
    pub https: bool,

    /// Skip the check for required programs
    #[arg(long)]
    pub skip_deps: bool,

    /// Don't ask any questions (uses the saved workspace if --workspace is not given)
    #[arg(short, long)]
    pub yes: bool,
}

/// A `NAME=PATH` pair from `--repo`.
#[derive(Debug, Clone)]
pub struct RepoArg {
    pub repo: &'static Repo,
    pub path: PathBuf,
}

fn parse_repo_arg(value: &str) -> Result<RepoArg, String> {
    let (name, path) = value
        .split_once('=')
        .ok_or_else(|| format!("expected NAME=PATH, got `{value}`"))?;
    let repo = repos::find(name.trim()).ok_or_else(|| {
        format!(
            "unknown repository `{name}`, expected one of: {}",
            repos::known_names()
        )
    })?;
    let path = path.trim();
    if path.is_empty() {
        return Err(format!("missing path for `{name}`"));
    }
    Ok(RepoArg {
        repo,
        path: PathBuf::from(path),
    })
}

/// Programs solo needs, and why.
const DEPENDENCIES: &[(&str, &str)] = &[
    ("git", "cloning and updating the repositories"),
    ("uv", "the Python tooling in solo-py"),
    ("npm", "building the web tools"),
];

pub fn run(args: &InitArgs) -> Result<()> {
    let interactive = !args.yes && ui::is_interactive();
    let original = Config::load()?;
    let mut config = original.clone();
    let mut failures = Vec::new();

    println!("✨ Solo setup\n");

    if !args.skip_deps {
        check_dependencies();
    }

    for arg in &args.repos {
        register(&mut config, arg.repo, &arg.path)?;
    }
    let skip: Vec<&str> = args.repos.iter().map(|arg| arg.repo.name).collect();

    let protocol = if args.https {
        Protocol::Https
    } else {
        Protocol::Ssh
    };
    match plan(args, &config, interactive)? {
        Plan::Clone(workspace) => {
            match setup_workspace(&mut config, &workspace, protocol, &skip) {
                Ok(failed) => failures = failed,
                Err(err) => {
                    // Keep the `--repo` registrations made before the workspace failed.
                    config.save_changes(&original)?;
                    return Err(err);
                }
            }
        }
        Plan::RegisterExisting => match prompt_for_existing(&mut config, protocol) {
            Ok(failed) => failures = failed,
            Err(err) => {
                config.save_changes(&original)?;
                return Err(err);
            }
        },
        Plan::Nothing => {}
    }

    let path = config.save_changes(&original)?;
    println!("\n📦 Repositories");
    print_repo_table(&config);
    println!("\n💾 Saved to {}", path.display());

    if !failures.is_empty() {
        bail!(
            "could not clone {}. Fix the problem above and run `solo init` again.",
            failures.join(", ")
        );
    }
    Ok(())
}

fn check_dependencies() {
    println!("🔍 Checking required programs");
    for (binary, purpose) in DEPENDENCIES {
        match which::which(binary) {
            Ok(path) => println!("  ✅ {binary:<4} {}", path.display()),
            Err(_) => println!("  ❌ {binary:<4} not found (needed for {purpose})"),
        }
    }
    println!();
}

enum Plan {
    Clone(PathBuf),
    RegisterExisting,
    Nothing,
}

/// Decides what to do after the `--repo` registrations were handled.
fn plan(args: &InitArgs, config: &Config, interactive: bool) -> Result<Plan> {
    if args.no_clone {
        return Ok(Plan::Nothing);
    }
    if let Some(workspace) = &args.workspace {
        return Ok(Plan::Clone(workspace.clone()));
    }
    // `--repo` without `--workspace` means "just register these".
    if !args.repos.is_empty() {
        return Ok(Plan::Nothing);
    }
    if !interactive {
        return Ok(match &config.workspace {
            Some(workspace) => Plan::Clone(workspace.clone()),
            None => {
                println!("⏭️  No workspace given, skipping cloning. Use --workspace <DIR>.");
                Plan::Nothing
            }
        });
    }

    let choices = [
        "Clone the repositories into a folder",
        "Use repositories I already cloned",
        "Skip",
    ];
    let choice = Select::new()
        .with_prompt("How do you want to set up the repositories?")
        .items(&choices)
        .default(0)
        .interact_opt()
        .context("prompt failed")?;

    Ok(match choice {
        Some(0) => {
            let start = config
                .workspace
                .clone()
                .filter(|dir| dir.is_dir())
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from("."));
            let picker =
                FolderPicker::new("Choose the folder to clone all repositories into", &start);
            match picker.run().context("folder picker failed")? {
                Some(dir) => Plan::Clone(dir),
                None => {
                    println!("⏭️  Cancelled, nothing cloned.");
                    Plan::Nothing
                }
            }
        }
        Some(1) => Plan::RegisterExisting,
        _ => Plan::Nothing,
    })
}

/// Clones every repository that isn't set up yet into `workspace`.
/// Returns the names of the repositories that failed to clone.
fn setup_workspace(
    config: &mut Config,
    workspace: &Path,
    protocol: Protocol,
    skip: &[&str],
) -> Result<Vec<&'static str>> {
    let workspace = repos::expand_tilde(workspace)?;
    fs::create_dir_all(&workspace)
        .with_context(|| format!("could not create {}", workspace.display()))?;
    let workspace = repos::resolve_path(&workspace)?;
    let workspace = workspace.as_path();
    println!("📂 Workspace: {}", workspace.display());
    config.workspace = Some(workspace.to_path_buf());

    let mut failures = Vec::new();
    for repo in repos::REPOS {
        if skip.contains(&repo.name) {
            continue;
        }
        let target = workspace.join(repo.name);

        if let Some(existing) = config.repo_path(repo.name)
            && existing != target
            && repos::is_git_repo(existing)
        {
            println!(
                "  ⏭️  {} already set up at {}",
                repo.name,
                existing.display()
            );
            continue;
        }

        if target.exists() {
            if repos::is_git_repo(&target) {
                println!("  ✅ {} already cloned", repo.name);
                config.set_repo(repo.name, target);
            } else {
                eprintln!(
                    "  ⚠️  {} exists but is not a git repository, skipping",
                    target.display()
                );
            }
            continue;
        }

        println!("  📥 Cloning {}", repo.name);
        match repos::clone(&repo.clone_url(protocol), &target) {
            Ok(()) => config.set_repo(repo.name, target),
            Err(err) => {
                eprintln!("  ❌ {err:#}");
                failures.push(repo.name);
            }
        }
    }
    Ok(failures)
}

/// Asks, for each repository, where the user cloned it by hand. A folder is chosen with
/// the folder picker (or typed). A repository that isn't cloned yet can be cloned into
/// a chosen folder instead.
fn prompt_for_existing(config: &mut Config, protocol: Protocol) -> Result<Vec<&'static str>> {
    let mut failures = Vec::new();
    for repo in repos::REPOS {
        let current = config
            .repo_path(repo.name)
            .filter(|path| repos::is_git_repo(path))
            .map(Path::to_path_buf);
        match &current {
            Some(path) => println!("\n📁 {} is at {}", repo.name, path.display()),
            None => println!("\n📁 {} ({}) is not set up", repo.name, repo.description),
        }

        loop {
            let mut choices = Vec::new();
            if current.is_some() {
                choices.push(Choice::Keep);
            }
            choices.extend([Choice::Pick, Choice::Type]);
            if current.is_none() {
                choices.extend([Choice::Clone, Choice::Skip]);
            }
            let labels: Vec<&str> = choices.iter().map(|choice| choice.label()).collect();
            let picked = Select::new()
                .with_prompt(repo.name)
                .items(&labels)
                .default(0)
                .interact_opt()
                .context("prompt failed")?;
            let Some(choice) = picked.map(|index| choices[index]) else {
                break;
            };

            let result = match choice {
                Choice::Keep | Choice::Skip => break,
                Choice::Pick => {
                    let title = format!(
                        "Choose your {} clone: open its folder, then press Space",
                        repo.name
                    );
                    match pick_folder(config, current.as_deref(), &title)? {
                        Some(dir) => register(config, repo, &dir),
                        None => continue,
                    }
                }
                Choice::Type => match ui::input(&format!("Folder of {}", repo.name)) {
                    Some(answer) => register(config, repo, Path::new(&answer)),
                    None => continue,
                },
                Choice::Clone => {
                    let title = format!(
                        "Choose the folder to clone {} into (it goes into {}/)",
                        repo.name, repo.name
                    );
                    match pick_folder(config, None, &title)? {
                        Some(dir) => match clone_one(config, repo, &dir, protocol) {
                            Ok(()) => Ok(()),
                            Err(err) => {
                                eprintln!("  ❌ {err:#}");
                                failures.push(repo.name);
                                break;
                            }
                        },
                        None => continue,
                    }
                }
            };
            match result {
                Ok(()) => break,
                Err(err) => eprintln!("  ❌ {err:#}"),
            }
        }
    }
    Ok(failures)
}

#[derive(Debug, Clone, Copy)]
enum Choice {
    Keep,
    Pick,
    Type,
    Clone,
    Skip,
}

impl Choice {
    fn label(self) -> &'static str {
        match self {
            Choice::Keep => "Keep it",
            Choice::Pick => "Choose its folder",
            Choice::Type => "Type its path",
            Choice::Clone => "Clone it into a folder",
            Choice::Skip => "Skip",
        }
    }
}

/// Shows the folder picker. It starts next to `near` (e.g. the current clone), else in
/// the workspace, else next to another registered repository, else here.
fn pick_folder(config: &Config, near: Option<&Path>, title: &str) -> Result<Option<PathBuf>> {
    let start = near
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .or_else(|| config.workspace.clone())
        .or_else(|| {
            repos::REPOS
                .iter()
                .filter_map(|repo| config.repo_path(repo.name))
                .find_map(|path| path.parent().map(Path::to_path_buf))
        })
        .filter(|dir| dir.is_dir())
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    FolderPicker::new(title, &start)
        .run()
        .context("folder picker failed")
}

/// Clones `repo` into `dir/<name>` and registers it.
fn clone_one(config: &mut Config, repo: &Repo, dir: &Path, protocol: Protocol) -> Result<()> {
    let target = repos::resolve_path(dir)?.join(repo.name);
    if repos::is_git_repo(&target) {
        println!("  ✅ {} already cloned", repo.name);
    } else {
        ensure!(
            !target.exists(),
            "{} exists but is not a git repository",
            target.display()
        );
        println!("  📥 Cloning {} into {}", repo.name, target.display());
        repos::clone(&repo.clone_url(protocol), &target)?;
    }
    register(config, repo, &target)
}

/// Validates that `path` is a clone of `repo` and saves it in the config.
fn register(config: &mut Config, repo: &Repo, path: &Path) -> Result<()> {
    let path = repos::resolve_path(path)?;
    if !path.is_dir() {
        bail!("{} is not a folder", path.display());
    }
    if !repos::is_git_repo(&path) {
        bail!("{} is not a git repository", path.display());
    }
    if let Ok(remote) = repos::git_output(&path, &["remote", "get-url", "origin"])
        && !remote.to_lowercase().contains(&repo.name.to_lowercase())
    {
        println!(
            "  ⚠️  {} has origin {remote}, which does not look like {}",
            path.display(),
            repo.name
        );
    }
    println!("  ✅ Registered {} at {}", repo.name, path.display());
    config.set_repo(repo.name, path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn parses_repo_args() {
        let arg = parse_repo_arg("solo-core=~/code/solo-core").unwrap();
        assert_eq!(arg.repo.name, "solo-core");
        assert_eq!(arg.path, PathBuf::from("~/code/solo-core"));
    }

    #[test]
    fn rejects_bad_repo_args() {
        assert!(parse_repo_arg("solo-core").is_err());
        assert!(parse_repo_arg("solo-core=").is_err());
        assert!(
            parse_repo_arg("nope=/tmp")
                .unwrap_err()
                .contains("solo-core")
        );
    }

    fn git_init(path: &Path) {
        fs::create_dir_all(path).unwrap();
        let status = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn register_saves_absolute_path() {
        let dir = tempfile::tempdir().unwrap();
        let clone = dir.path().join("solo-core");
        git_init(&clone);

        let mut config = Config::default();
        let repo = repos::find("solo-core").unwrap();
        register(&mut config, repo, &clone.join(".")).unwrap();

        assert_eq!(
            config.repo_path("solo-core").unwrap(),
            clone.canonicalize().unwrap()
        );
    }

    #[test]
    fn register_rejects_non_git_folders() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        let repo = repos::find("solo-core").unwrap();
        assert!(register(&mut config, repo, dir.path()).is_err());
        assert!(config.repos.is_empty());
    }

    #[test]
    fn workspace_picks_up_existing_clones() {
        let dir = tempfile::tempdir().unwrap();
        // Pretend every repository is already cloned so nothing hits the network.
        for repo in repos::REPOS {
            git_init(&dir.path().join(repo.name));
        }

        let mut config = Config::default();
        let failures =
            setup_workspace(&mut config, dir.path(), Protocol::Https, &["solo-docs"]).unwrap();

        assert!(failures.is_empty());
        assert_eq!(
            config.workspace.as_deref(),
            Some(dir.path().canonicalize().unwrap().as_path())
        );
        assert!(config.repo_path("solo-core").is_some());
        assert!(
            config.repo_path("solo-docs").is_none(),
            "skipped repos stay unset"
        );
    }
}
