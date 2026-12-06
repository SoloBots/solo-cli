//! Persistent configuration shared by every `solo` command.
//!
//! The config lives in `config.toml` inside the solo config directory:
//!
//! * `$SOLO_CONFIG_DIR` if it is set,
//! * otherwise `$XDG_CONFIG_HOME/solo`,
//! * otherwise `~/.config/solo` (`%APPDATA%\solo` on Windows).
//!
//! `solo init` writes the local path of every repository it clones or
//! registers, so later commands can look them up with [`Config::repo_path`]
//! or [`Config::require_repo`].

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// Environment variable that overrides the config directory.
pub const CONFIG_DIR_ENV: &str = "SOLO_CONFIG_DIR";

const CONFIG_FILE_NAME: &str = "config.toml";

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Folder that `solo init` clones repositories into.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<PathBuf>,
    /// Local checkout of each repository, keyed by repository name.
    pub repos: BTreeMap<String, PathBuf>,
}

impl Config {
    /// Directory that holds the config file.
    pub fn dir() -> Result<PathBuf> {
        if let Some(dir) = std::env::var_os(CONFIG_DIR_ENV).filter(|d| !d.is_empty()) {
            return Ok(PathBuf::from(dir));
        }
        default_config_dir()
            .map(|dir| dir.join("solo"))
            .with_context(|| {
                format!("could not find a config directory, set {CONFIG_DIR_ENV} to choose one")
            })
    }

    /// Full path of the config file.
    pub fn path() -> Result<PathBuf> {
        Ok(Self::dir()?.join(CONFIG_FILE_NAME))
    }

    /// Loads the config, or returns an empty one if none has been written yet.
    pub fn load() -> Result<Self> {
        Self::load_from(&Self::path()?)
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        match fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text)
                .with_context(|| format!("failed to parse config file {}", path.display())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => {
                Err(err).with_context(|| format!("failed to read config file {}", path.display()))
            }
        }
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let text = toml::to_string_pretty(self).context("failed to serialize config")?;
        // Write to a uniquely named temporary file and rename it into place, so a crash or a
        // second `solo` process never leaves a half-written config behind.
        let dir = path.parent().unwrap_or(Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(dir)
            .with_context(|| format!("failed to create a temporary file in {}", dir.display()))?;
        tmp.write_all(text.as_bytes())
            .with_context(|| format!("failed to write {}", tmp.path().display()))?;
        tmp.persist(path)
            .with_context(|| format!("failed to write {}", path.display()))?;
        Ok(())
    }

    /// Saves the changes made since `original` was loaded on top of the config that is on
    /// disk now. Entries that another `solo` process saved in the meantime are kept.
    pub fn save_changes(&self, original: &Config) -> Result<PathBuf> {
        let path = Self::path()?;
        let mut latest = Self::load_from(&path)?;
        latest.apply_changes(original, self);
        latest.save_to(&path)?;
        Ok(path)
    }

    /// Applies every difference between `original` and `updated` to `self`.
    fn apply_changes(&mut self, original: &Config, updated: &Config) {
        if updated.workspace != original.workspace {
            self.workspace.clone_from(&updated.workspace);
        }
        for (name, path) in &updated.repos {
            if original.repos.get(name) != Some(path) {
                self.repos.insert(name.clone(), path.clone());
            }
        }
    }

    /// Local path of a repository, if it has been registered.
    pub fn repo_path(&self, name: &str) -> Option<&Path> {
        self.repos.get(name).map(PathBuf::as_path)
    }

    /// Local path of a repository, or an error that tells the user how to register it.
    pub fn require_repo(&self, name: &str) -> Result<&Path> {
        let Some(path) = self.repo_path(name) else {
            bail!(
                "the {name} repository is not set up yet.\n\
                 Run `solo init` to clone it, or `solo init --repo {name}=<path>` \
                 if you already cloned it yourself."
            );
        };
        if !path.is_dir() {
            bail!(
                "the {name} repository is registered at {}, but that folder no longer exists.\n\
                 Run `solo init --repo {name}=<path>` to point solo at its new location.",
                path.display()
            );
        }
        Ok(path)
    }

    pub fn set_repo(&mut self, name: impl Into<String>, path: PathBuf) {
        self.repos.insert(name.into(), path);
    }
}

#[cfg(windows)]
fn default_config_dir() -> Option<PathBuf> {
    dirs::config_dir()
}

#[cfg(not(windows))]
fn default_config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_loads_empty_config() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::load_from(&dir.path().join("config.toml")).unwrap();
        assert_eq!(config, Config::default());
    }

    #[test]
    fn round_trips_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("config.toml");

        let mut config = Config {
            workspace: Some(PathBuf::from("/home/robot/code")),
            ..Config::default()
        };
        config.set_repo("solo-core", PathBuf::from("/home/robot/code/solo-core"));
        config.save_to(&path).unwrap();

        assert_eq!(Config::load_from(&path).unwrap(), config);
    }

    #[test]
    fn apply_changes_keeps_entries_saved_by_others() {
        let original = Config::default();
        let mut updated = original.clone();
        updated.set_repo("solo-core", PathBuf::from("/mine/solo-core"));

        // Another process registered solo-docs while we were busy.
        let mut on_disk = Config::default();
        on_disk.set_repo("solo-docs", PathBuf::from("/theirs/solo-docs"));
        on_disk.apply_changes(&original, &updated);

        assert_eq!(
            on_disk.repo_path("solo-core"),
            Some(Path::new("/mine/solo-core"))
        );
        assert_eq!(
            on_disk.repo_path("solo-docs"),
            Some(Path::new("/theirs/solo-docs"))
        );
    }

    #[test]
    fn require_repo_explains_how_to_register() {
        let err = Config::default().require_repo("solo-core").unwrap_err();
        assert!(
            err.to_string()
                .contains("solo init --repo solo-core=<path>")
        );
    }

    #[test]
    fn require_repo_rejects_deleted_folders() {
        let mut config = Config::default();
        config.set_repo("solo-core", PathBuf::from("/definitely/not/here"));
        assert!(config.require_repo("solo-core").is_err());
    }
}
