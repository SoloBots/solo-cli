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
    /// Login and folders on the HPC cluster, used by `solo ml`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hpc: Option<HpcConfig>,
    /// Settings for `solo ml` commands that run on this machine.
    #[serde(skip_serializing_if = "LocalConfig::is_empty")]
    pub local: LocalConfig,
}

/// The `[local]` table: what `solo ml` uses on this machine instead of on the cluster.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LocalConfig {
    /// Environment variables for `solo ml promote` and `solo ml run --local`, e.g.
    /// `MLFLOW_TRACKING_URI`. A variable that is set in the shell wins.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

impl LocalConfig {
    fn is_empty(&self) -> bool {
        self.env.is_empty()
    }

    /// Value of a variable: the shell's if it is set there, otherwise the one in `[local.env]`.
    pub fn var(&self, name: &str) -> Option<String> {
        if std::env::var_os(name).is_some() {
            return std::env::var(name).ok();
        }
        self.env.get(name).cloned()
    }

    /// The variables of `[local.env]` that the shell does not set itself.
    pub fn additional_env(&self) -> BTreeMap<String, String> {
        self.env
            .iter()
            .filter(|(name, _)| std::env::var_os(name).is_none())
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect()
    }
}

/// The `[hpc]` table: where `solo ml` submits training jobs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HpcConfig {
    /// SSH login node, e.g. `slurm-login.hpc-service.hu-berlin.de`.
    pub host: String,
    /// User name on the cluster.
    pub user: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    /// Private key to log in with. Without it the SSH agent and the default keys in ~/.ssh are tried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<PathBuf>,
    /// Folder on the cluster (on lustre) that holds runs, caches and datasets.
    pub root: String,
    /// uv's package cache on the cluster. Defaults to `<root>/uv_cache`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uv_cache_dir: Option<String>,
    /// Run `uv sync` on the login node before submitting, for compute nodes without internet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sync_on_login: bool,
    /// Extra environment variables for every job, e.g. `MLFLOW_TRACKING_URI`.
    /// Put secrets in `~/.config/solo-ml/env` on the cluster instead.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

fn default_ssh_port() -> u16 {
    22
}

impl HpcConfig {
    pub fn uv_cache_dir(&self) -> String {
        self.uv_cache_dir
            .clone()
            .unwrap_or_else(|| format!("{}/uv_cache", self.root.trim_end_matches('/')))
    }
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
        if updated.hpc != original.hpc {
            self.hpc.clone_from(&updated.hpc);
        }
        if updated.local != original.local {
            self.local.clone_from(&updated.local);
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

    /// The `[hpc]` table, or an error that shows how to write one.
    pub fn require_hpc(&self) -> Result<&HpcConfig> {
        self.hpc.as_ref().with_context(|| {
            format!(
                "the HPC cluster is not set up yet.\n\
                 Run `solo ml setup`, or add this to {}:\n\n\
                 [hpc]\n\
                 host = \"slurm-login.hpc-service.hu-berlin.de\"\n\
                 user = \"<your cluster user>\"\n\
                 root = \"/lustre/<group>/<user>/solo-ml\"",
                Self::path()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| "config.toml".into())
            )
        })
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
    fn hpc_table_round_trips_and_defaults() {
        let text = r#"
            [hpc]
            host = "login.example.org"
            user = "me"
            root = "/lustre/me/solo-ml/"
            [hpc.env]
            MLFLOW_TRACKING_URI = "https://mlflow.example.org"
        "#;
        let config: Config = toml::from_str(text).unwrap();
        let hpc = config.require_hpc().unwrap();
        assert_eq!(hpc.port, 22);
        assert_eq!(hpc.uv_cache_dir(), "/lustre/me/solo-ml/uv_cache");
        assert!(!hpc.sync_on_login);
        let again: Config = toml::from_str(&toml::to_string_pretty(&config).unwrap()).unwrap();
        assert_eq!(again, config);
    }

    #[test]
    fn local_env_round_trips_and_the_shell_wins() {
        let text = r#"
            [local.env]
            SOLO_TEST_ONLY_IN_CONFIG = "config"
            PATH = "config"
        "#;
        let config: Config = toml::from_str(text).unwrap();
        let again: Config = toml::from_str(&toml::to_string_pretty(&config).unwrap()).unwrap();
        assert_eq!(again, config);

        let local = &config.local;
        assert_eq!(
            local.var("SOLO_TEST_ONLY_IN_CONFIG").as_deref(),
            Some("config")
        );
        assert_eq!(local.var("PATH"), std::env::var("PATH").ok());
        assert_eq!(local.var("SOLO_TEST_NOWHERE"), None);
        assert_eq!(
            local.additional_env().into_keys().collect::<Vec<_>>(),
            ["SOLO_TEST_ONLY_IN_CONFIG"]
        );
        // Variables belong in [local.env], not directly in [local].
        assert!(toml::from_str::<Config>("[local]\nHF_TOKEN = \"x\"").is_err());
        assert!(
            !toml::to_string_pretty(&Config::default())
                .unwrap()
                .contains("local")
        );
    }

    #[test]
    fn apply_changes_saves_the_hpc_table() {
        let original = Config::default();
        let mut updated = original.clone();
        updated.hpc = Some(HpcConfig {
            host: "h".into(),
            user: "u".into(),
            port: 22,
            identity: None,
            root: "/r".into(),
            uv_cache_dir: None,
            sync_on_login: false,
            env: BTreeMap::new(),
        });
        let mut on_disk = Config::default();
        on_disk.apply_changes(&original, &updated);
        assert_eq!(on_disk.hpc, updated.hpc);
    }

    #[test]
    fn require_repo_rejects_deleted_folders() {
        let mut config = Config::default();
        config.set_repo("solo-core", PathBuf::from("/definitely/not/here"));
        assert!(config.require_repo("solo-core").is_err());
    }
}
