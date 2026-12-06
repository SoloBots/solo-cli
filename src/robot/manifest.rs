//! The list of files `solo robot init` copies to a robot.
//!
//! The list lives in the solo-core repository (`robot/files.toml`) rather than in
//! this tool, so it always matches the solo-core branch that is checked out.

use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

/// Location of the manifest inside the solo-core repository.
pub const MANIFEST_PATH: &str = "robot/files.toml";

/// Newest manifest format this version of solo understands.
pub const SUPPORTED_VERSION: u32 = 1;

const DEFAULT_MODE: u32 = 0o644;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    version: u32,
    #[serde(default)]
    after: Vec<String>,
    #[serde(default)]
    files: Vec<RawEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEntry {
    source: PathBuf,
    target: String,
    mode: Option<String>,
    #[serde(default)]
    root: bool,
}

/// A validated manifest with every folder expanded into single files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub files: Vec<FileCopy>,
    /// Shell commands run as root after all files are in place.
    pub after: Vec<String>,
}

/// One file to copy to the robot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCopy {
    /// Absolute path of the file on this machine.
    pub source: PathBuf,
    /// Path relative to the repository root, for display.
    pub display_source: String,
    /// Absolute path on the robot.
    pub target: String,
    pub mode: u32,
    pub root: bool,
}

impl Manifest {
    /// Reads `robot/files.toml` from the solo-core checkout at `repo`.
    pub fn load(repo: &Path) -> Result<Self> {
        let path = repo.join(MANIFEST_PATH);
        let text = fs::read_to_string(&path).with_context(|| {
            format!(
                "could not read {}. Is your solo-core checkout up to date?",
                path.display()
            )
        })?;
        Self::parse(&text, repo).with_context(|| format!("invalid {}", path.display()))
    }

    pub fn parse(text: &str, repo: &Path) -> Result<Self> {
        let raw: RawManifest = toml::from_str(text)?;
        if raw.version > SUPPORTED_VERSION {
            bail!(
                "the manifest uses format version {}, but this solo only understands version \
                 {SUPPORTED_VERSION}. Update solo-cli.",
                raw.version
            );
        }

        let repo = repo
            .canonicalize()
            .with_context(|| format!("{} does not exist", repo.display()))?;
        let mut files = Vec::new();
        for entry in raw.files {
            expand(&repo, entry, &mut files)?;
        }
        Ok(Self {
            files,
            after: raw.after,
        })
    }

    pub fn needs_root(&self) -> bool {
        !self.after.is_empty() || self.files.iter().any(|file| file.root)
    }
}

/// Validates one entry and appends the file(s) it stands for.
fn expand(repo: &Path, entry: RawEntry, out: &mut Vec<FileCopy>) -> Result<()> {
    let shown = entry.source.display().to_string();
    ensure!(
        entry
            .source
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
        "source `{shown}` must be a relative path inside solo-core"
    );
    ensure!(
        entry.target.starts_with('/'),
        "target `{}` must be an absolute path",
        entry.target
    );
    let mode = match &entry.mode {
        Some(mode) => parse_mode(mode)?,
        None => DEFAULT_MODE,
    };

    let source = repo.join(&entry.source);
    if source.is_file() {
        out.push(FileCopy {
            source,
            display_source: shown,
            target: entry.target,
            mode,
            root: entry.root,
        });
        return Ok(());
    }
    ensure!(source.is_dir(), "source `{shown}` does not exist");

    let mut found = Vec::new();
    collect_files(&source, &mut found)?;
    found.sort();
    ensure!(!found.is_empty(), "source folder `{shown}` is empty");
    for file in found {
        let relative = file.strip_prefix(&source).expect("collected below source");
        let relative: Vec<String> = relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        out.push(FileCopy {
            display_source: format!("{shown}/{}", relative.join("/")),
            target: format!(
                "{}/{}",
                entry.target.trim_end_matches('/'),
                relative.join("/")
            ),
            source: file,
            mode,
            root: entry.root,
        });
    }
    Ok(())
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("could not read {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            collect_files(&path, out)?;
        } else if path.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

fn parse_mode(mode: &str) -> Result<u32> {
    let value = u32::from_str_radix(mode, 8)
        .ok()
        .filter(|value| *value <= 0o7777)
        .with_context(|| format!("mode `{mode}` is not an octal permission like \"755\""))?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("media/sub")).unwrap();
        fs::write(dir.path().join("media/b.wav"), "b").unwrap();
        fs::write(dir.path().join("media/a.wav"), "a").unwrap();
        fs::write(dir.path().join("media/sub/c.wav"), "c").unwrap();
        fs::write(dir.path().join("script"), "#!/bin/sh").unwrap();
        dir
    }

    #[test]
    fn expands_folders_and_reads_options() {
        let repo = repo();
        let manifest = Manifest::parse(
            r#"
            version = 1
            after = ["systemctl daemon-reload"]

            [[files]]
            source = "media"
            target = "/home/booster/media/"

            [[files]]
            source = "script"
            target = "/usr/bin/script"
            mode = "755"
            root = true
            "#,
            repo.path(),
        )
        .unwrap();

        let targets: Vec<_> = manifest.files.iter().map(|f| f.target.as_str()).collect();
        assert_eq!(
            targets,
            [
                "/home/booster/media/a.wav",
                "/home/booster/media/b.wav",
                "/home/booster/media/sub/c.wav",
                "/usr/bin/script",
            ]
        );
        assert_eq!(manifest.files[0].mode, 0o644);
        assert_eq!(manifest.files[2].display_source, "media/sub/c.wav");
        assert_eq!(manifest.files[3].mode, 0o755);
        assert!(manifest.files[3].root);
        assert!(manifest.needs_root());
    }

    #[test]
    fn rejects_bad_entries() {
        let repo = repo();
        let parse = |files: &str| Manifest::parse(&format!("version = 1\n{files}"), repo.path());

        assert!(parse("[[files]]\nsource = \"../etc\"\ntarget = \"/x\"").is_err());
        assert!(parse("[[files]]\nsource = \"script\"\ntarget = \"relative\"").is_err());
        assert!(parse("[[files]]\nsource = \"missing\"\ntarget = \"/x\"").is_err());
        assert!(parse("[[files]]\nsource = \"script\"\ntarget = \"/x\"\nmode = \"9\"").is_err());
        assert!(parse("[[files]]\nsource = \"script\"\ntarget = \"/x\"\ntypo = 1").is_err());
    }

    #[test]
    fn rejects_newer_versions() {
        let repo = repo();
        let err = Manifest::parse("version = 2", repo.path()).unwrap_err();
        assert!(err.to_string().contains("Update solo-cli"));
    }

    #[test]
    fn parses_the_real_solo_core_manifest_format() {
        let repo = repo();
        fs::create_dir_all(repo.path().join("robot")).unwrap();
        fs::write(repo.path().join("robot/x"), "x").unwrap();
        fs::write(
            repo.path().join(MANIFEST_PATH),
            "version = 1\n[[files]]\nsource = \"robot/x\"\ntarget = \"/x\"\n",
        )
        .unwrap();
        let manifest = Manifest::load(repo.path()).unwrap();
        assert_eq!(manifest.files.len(), 1);
        assert!(!manifest.needs_root());
    }
}
