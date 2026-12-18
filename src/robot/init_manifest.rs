//! The init manifest: what `solo robot init` copies to a robot once, to set it up.
//!
//! It lives in solo-core at [`PATH`] rather than in this tool, so it always matches
//! the solo-core branch that is checked out. It only lists files and the commands to
//! run after copying them. Building and deploying the robot program is not part of
//! init: that is the deploy manifest ([`super::deploy_manifest`]).

use std::path::Path;

use anyhow::{Context, Result};
use serde::Deserialize;

use super::files::{self, FileCopy, FileEntry};

/// Location of the init manifest inside the solo-core repository.
pub const PATH: &str = "config/init/init_manifest.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    version: u32,
    #[serde(default)]
    after: Vec<String>,
    #[serde(default)]
    files: Vec<FileEntry>,
}

/// A validated init manifest with every folder expanded into single files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitManifest {
    pub files: Vec<FileCopy>,
    /// Shell commands run as root after all files are in place.
    pub after: Vec<String>,
}

impl InitManifest {
    /// Reads [`PATH`] from the solo-core checkout at `repo`.
    pub fn load(repo: &Path) -> Result<Self> {
        let (text, path) = files::read(repo, PATH)?;
        Self::parse(&text, repo).with_context(|| format!("invalid {}", path.display()))
    }

    pub fn parse(text: &str, repo: &Path) -> Result<Self> {
        let raw: Raw = toml::from_str(text)?;
        files::check_version(raw.version)?;
        Ok(Self {
            files: files::expand_all(repo, raw.files)?,
            after: raw.after,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::robot::files::tests::repo;

    #[test]
    fn reads_files_and_after_commands() {
        let repo = repo();
        fs::create_dir_all(repo.path().join("config/init")).unwrap();
        fs::write(
            repo.path().join(PATH),
            r#"
            version = 1
            after = ["systemctl daemon-reload"]

            [[files]]
            source = "script"
            target = "/usr/bin/script"
            root = true
            "#,
        )
        .unwrap();
        let manifest = InitManifest::load(repo.path()).unwrap();
        assert_eq!(manifest.files.len(), 1);
        assert_eq!(manifest.after, ["systemctl daemon-reload"]);
    }

    #[test]
    fn has_no_build_or_player() {
        let repo = repo();
        let build = "version = 1\n[build]\ntarget = \"x\"\nbinaries = []";
        assert!(InitManifest::parse(build, repo.path()).is_err());
        let player = "version = 1\n[player]\ntarget = \"/x\"";
        assert!(InitManifest::parse(player, repo.path()).is_err());
    }

    #[test]
    fn rejects_newer_versions() {
        let repo = repo();
        assert!(InitManifest::parse("version = 2", repo.path()).is_err());
    }
}
