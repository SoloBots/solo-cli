//! The repositories that make up a SoloBots workspace, plus small git helpers.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

/// A repository that `solo init` knows how to clone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Repo {
    /// GitHub owner (user or organisation).
    pub owner: &'static str,
    /// Repository name. Also the folder name it is cloned into and its key in the config.
    pub name: &'static str,
    /// One line describing what the repository is for.
    pub description: &'static str,
    /// Always clone over HTTPS, e.g. for public third-party repositories.
    pub https_only: bool,
}

/// Every repository `solo init` sets up, in clone order.
pub const REPOS: &[Repo] = &[
    Repo::solobots("solo-cli", "This command line tool"),
    Repo::solobots("solo-docs", "Team documentation"),
    Repo::solobots("solo-core", "Monolithic robot control software"),
    Repo::solobots("solo-ml", "Training tasks that run on the HPC cluster"),
    Repo::solobots("Network-Manager", "Robot network configuration"),
    Repo {
        owner: "RoboCup-HumanoidSoccerLeague",
        name: "GameController",
        description: "Official RoboCup Humanoid League GameController",
        https_only: true,
    },
];

/// How to talk to GitHub when cloning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Protocol {
    /// `git@github.com:owner/name.git`, needs an SSH key registered with GitHub.
    #[default]
    Ssh,
    /// `https://github.com/owner/name.git`.
    Https,
}

impl Repo {
    const fn solobots(name: &'static str, description: &'static str) -> Self {
        Self {
            owner: "SoloBots",
            name,
            description,
            https_only: false,
        }
    }

    pub fn clone_url(&self, protocol: Protocol) -> String {
        match (protocol, self.https_only) {
            (Protocol::Ssh, false) => format!("git@github.com:{}/{}.git", self.owner, self.name),
            _ => format!("https://github.com/{}/{}.git", self.owner, self.name),
        }
    }
}

/// Looks up a known repository by name, ignoring case.
pub fn find(name: &str) -> Option<&'static Repo> {
    REPOS
        .iter()
        .find(|repo| repo.name.eq_ignore_ascii_case(name))
}

/// Comma separated list of all known repository names, for error messages.
pub fn known_names() -> String {
    REPOS
        .iter()
        .map(|repo| repo.name)
        .collect::<Vec<_>>()
        .join(", ")
}

/// True if `path` is the root of a git working tree that git itself can open.
/// Linked worktrees (where `.git` is a file) are accepted.
pub fn is_git_repo(path: &Path) -> bool {
    if !path.join(".git").exists() {
        return false;
    }
    let (Ok(toplevel), Ok(path)) = (
        git_output(path, &["rev-parse", "--show-toplevel"]),
        path.canonicalize(),
    ) else {
        return false;
    };
    Path::new(&toplevel)
        .canonicalize()
        .is_ok_and(|toplevel| toplevel == path)
}

/// Runs `git clone <url> <dest>`, streaming git's output to the terminal.
pub fn clone(url: &str, dest: &Path) -> Result<()> {
    let status = Command::new("git")
        .arg("clone")
        .arg(url)
        .arg(dest)
        .status()
        .context("failed to run git, is it installed?")?;
    if !status.success() {
        bail!("git clone {url} failed ({status})");
    }
    Ok(())
}

/// Runs a git command inside `repo` and returns its trimmed stdout.
pub fn git_output(repo: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .context("failed to run git, is it installed?")?;
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Replaces a leading `~` with the home directory.
pub fn expand_tilde(path: &Path) -> Result<PathBuf> {
    match path.strip_prefix("~") {
        Ok(rest) => Ok(dirs::home_dir()
            .context("could not determine your home directory")?
            .join(rest)),
        Err(_) => Ok(path.to_path_buf()),
    }
}

/// Runs a git command inside `repo` and reports whether it exited successfully.
/// Only a failure to start git is an error.
pub fn git_succeeds(repo: &Path, args: &[&str]) -> Result<bool> {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .context("failed to run git, is it installed?")?;
    Ok(status.success())
}

/// Expands a leading `~` and turns `path` into a clean absolute path.
/// Fails if the path does not exist.
pub fn resolve_path(path: &Path) -> Result<PathBuf> {
    let expanded = expand_tilde(path)?;
    expanded
        .canonicalize()
        .with_context(|| format!("{} does not exist", expanded.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_clone_urls() {
        let core = find("solo-core").unwrap();
        assert_eq!(
            core.clone_url(Protocol::Ssh),
            "git@github.com:SoloBots/solo-core.git"
        );
        assert_eq!(
            core.clone_url(Protocol::Https),
            "https://github.com/SoloBots/solo-core.git"
        );
    }

    #[test]
    fn https_only_repos_ignore_ssh() {
        let gc = find("GameController").unwrap();
        assert!(gc.clone_url(Protocol::Ssh).starts_with("https://"));
    }

    #[test]
    fn find_ignores_case() {
        assert_eq!(find("network-manager").unwrap().name, "Network-Manager");
        assert!(find("not-a-repo").is_none());
    }

    #[test]
    fn repo_names_are_unique() {
        for (i, repo) in REPOS.iter().enumerate() {
            assert!(
                REPOS[i + 1..]
                    .iter()
                    .all(|other| !other.name.eq_ignore_ascii_case(repo.name)),
                "duplicate repo {}",
                repo.name
            );
        }
    }

    #[test]
    fn resolve_path_makes_paths_absolute() {
        let dir = tempfile::tempdir().unwrap();
        let resolved = resolve_path(&dir.path().join(".")).unwrap();
        assert!(resolved.is_absolute());
        assert_eq!(resolved, dir.path().canonicalize().unwrap());
    }
}
