//! The deploy manifest: how `solo core build` builds solo-core for the robot and what
//! `solo core deploy` copies after every build.
//!
//! It lives in solo-core at [`PATH`], so it always matches the branch that is checked
//! out. It has three parts:
//!
//! - `[build]`: the Rust target, the binaries and extra commands ([`Build`]).
//! - `[[files]]`: what to copy, including build results in `target/`.
//! - `[player]`: where `--player` writes the robot's player number ([`PlayerFile`]).
//!
//! The one-time robot setup is not part of deploying: that is the init manifest
//! ([`super::init_manifest`]).

use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use super::files::{self, FileCopy, FileEntry};

/// Location of the deploy manifest inside the solo-core repository.
pub const PATH: &str = "robot/deploy.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    version: u32,
    build: Build,
    #[serde(default)]
    files: Vec<FileEntry>,
    player: Option<PlayerFile>,
}

/// How to build solo-core for the robot, the `[build]` table.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    /// Rust target triple of the robot, e.g. `aarch64-unknown-linux-musl`.
    pub target: String,
    /// Binaries built with `cargo build --release --target <target>`.
    pub binaries: Vec<String>,
    /// Commands run on this machine after cargo build, from the root of solo-core.
    #[serde(default)]
    pub commands: Vec<String>,
}

/// Where `solo core deploy --player` writes the robot's player number, the `[player]`
/// table.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlayerFile {
    /// Absolute path on the robot, e.g. `/home/booster/solo/config/private/player.toml`.
    pub target: String,
}

/// A validated deploy manifest with every folder expanded into single files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployManifest {
    pub build: Build,
    pub files: Vec<FileCopy>,
    /// Where the player number goes, if this solo-core version supports it.
    pub player: Option<PlayerFile>,
}

impl DeployManifest {
    /// Reads only the `[build]` table, before the files it lists are built.
    pub fn load_build(repo: &Path) -> Result<Build> {
        let (text, path) = files::read(repo, PATH)?;
        let raw = parse_raw(&text).with_context(|| format!("invalid {}", path.display()))?;
        Ok(raw.build)
    }

    /// Reads the whole manifest. Every source must exist, so call it only after
    /// building.
    pub fn load(repo: &Path) -> Result<Self> {
        let (text, path) = files::read(repo, PATH)?;
        Self::parse(&text, repo).with_context(|| format!("invalid {}", path.display()))
    }

    pub fn parse(text: &str, repo: &Path) -> Result<Self> {
        let raw = parse_raw(text)?;
        if let Some(player) = &raw.player {
            ensure!(
                player.target.starts_with('/'),
                "[player] target `{}` must be an absolute path",
                player.target
            );
        }
        Ok(Self {
            build: raw.build,
            files: files::expand_all(repo, raw.files)?,
            player: raw.player,
        })
    }
}

fn parse_raw(text: &str) -> Result<Raw> {
    let raw: Raw = toml::from_str(text)?;
    files::check_version(raw.version)?;
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::robot::files::tests::repo;

    const DEPLOY: &str = r#"
        version = 1

        [build]
        target = "aarch64-unknown-linux-musl"
        binaries = ["solo"]
        commands = ["cargo run --bin yabslc"]

        [[files]]
        source = "target/aarch64-unknown-linux-musl/release/solo"
        target = "/home/booster/solo/solo"
        mode = "755"

        [player]
        target = "/home/booster/solo/config/private/player.toml"
    "#;

    #[test]
    fn reads_the_build_table_before_the_files_exist() {
        let repo = repo();
        fs::create_dir_all(repo.path().join("robot")).unwrap();
        fs::write(repo.path().join(PATH), DEPLOY).unwrap();

        let build = DeployManifest::load_build(repo.path()).unwrap();
        assert_eq!(build.target, "aarch64-unknown-linux-musl");
        assert_eq!(build.binaries, ["solo"]);
        assert_eq!(build.commands, ["cargo run --bin yabslc"]);
        // The binary isn't built yet, so the file list can't be read.
        assert!(DeployManifest::load(repo.path()).is_err());

        let binary = repo
            .path()
            .join("target/aarch64-unknown-linux-musl/release");
        fs::create_dir_all(&binary).unwrap();
        fs::write(binary.join("solo"), "elf").unwrap();
        let manifest = DeployManifest::load(repo.path()).unwrap();
        assert_eq!(manifest.files[0].target, "/home/booster/solo/solo");
        assert_eq!(manifest.files[0].mode, 0o755);
        assert_eq!(
            manifest.player.unwrap().target,
            "/home/booster/solo/config/private/player.toml"
        );
    }

    #[test]
    fn needs_a_build_table_and_has_no_after_commands() {
        let repo = repo();
        assert!(DeployManifest::parse("version = 1", repo.path()).is_err());
        let after = "version = 1\nafter = [\"reboot\"]\n[build]\ntarget = \"x\"\nbinaries = []";
        assert!(DeployManifest::parse(after, repo.path()).is_err());
    }

    #[test]
    fn rejects_a_relative_player_target() {
        let repo = repo();
        let text =
            "version = 1\n[build]\ntarget = \"x\"\nbinaries = []\n[player]\ntarget = \"p.toml\"";
        assert!(DeployManifest::parse(text, repo.path()).is_err());
    }
}
