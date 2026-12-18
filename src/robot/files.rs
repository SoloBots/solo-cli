//! The `[[files]]` entries that both solo-core manifests use, and what they share:
//! reading the file and checking its format version.
//!
//! An entry names a `source` in solo-core and a `target` on the robot. A folder source
//! is expanded into one [`FileCopy`] per file in it.

use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

/// Newest manifest format this version of solo understands.
pub const SUPPORTED_VERSION: u32 = 1;

const DEFAULT_MODE: u32 = 0o644;

/// One `[[files]]` entry as written in a manifest.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileEntry {
    source: PathBuf,
    target: String,
    mode: Option<String>,
    #[serde(default)]
    root: bool,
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

/// Reads the manifest at `relative` in the solo-core checkout at `repo`. Returns its
/// text and full path (for error messages).
pub fn read(repo: &Path, relative: &str) -> Result<(String, PathBuf)> {
    let path = repo.join(relative);
    let text = fs::read_to_string(&path).with_context(|| {
        format!(
            "could not read {}. Is your solo-core checkout up to date?",
            path.display()
        )
    })?;
    Ok((text, path))
}

/// Fails if a manifest is newer than this solo understands.
pub fn check_version(version: u32) -> Result<()> {
    if version > SUPPORTED_VERSION {
        bail!(
            "the manifest uses format version {version}, but this solo only understands \
             version {SUPPORTED_VERSION}. Update solo-cli."
        );
    }
    Ok(())
}

/// Validates every entry and expands folders into single files. Every source must
/// exist below `repo`.
pub fn expand_all(repo: &Path, entries: Vec<FileEntry>) -> Result<Vec<FileCopy>> {
    let repo = repo
        .canonicalize()
        .with_context(|| format!("{} does not exist", repo.display()))?;
    let mut files = Vec::new();
    for entry in entries {
        expand(&repo, entry, &mut files)?;
    }
    Ok(files)
}

/// Validates one entry and appends the file(s) it stands for.
fn expand(repo: &Path, entry: FileEntry, out: &mut Vec<FileCopy>) -> Result<()> {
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
pub(crate) mod tests {
    use super::*;

    /// A fake solo-core checkout with a few files.
    pub(crate) fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("media/sub")).unwrap();
        fs::write(dir.path().join("media/b.wav"), "b").unwrap();
        fs::write(dir.path().join("media/a.wav"), "a").unwrap();
        fs::write(dir.path().join("media/sub/c.wav"), "c").unwrap();
        fs::write(dir.path().join("script"), "#!/bin/sh").unwrap();
        dir
    }

    #[derive(Deserialize)]
    struct Files {
        files: Vec<FileEntry>,
    }

    fn expand_toml(repo: &Path, text: &str) -> Result<Vec<FileCopy>> {
        let files: Files = toml::from_str(text)?;
        expand_all(repo, files.files)
    }

    #[test]
    fn expands_folders_and_reads_options() {
        let repo = repo();
        let files = expand_toml(
            repo.path(),
            r#"
            [[files]]
            source = "media"
            target = "/home/booster/media/"

            [[files]]
            source = "script"
            target = "/usr/bin/script"
            mode = "755"
            root = true
            "#,
        )
        .unwrap();

        let targets: Vec<_> = files.iter().map(|f| f.target.as_str()).collect();
        assert_eq!(
            targets,
            [
                "/home/booster/media/a.wav",
                "/home/booster/media/b.wav",
                "/home/booster/media/sub/c.wav",
                "/usr/bin/script",
            ]
        );
        assert_eq!(files[0].mode, 0o644);
        assert_eq!(files[2].display_source, "media/sub/c.wav");
        assert_eq!(files[3].mode, 0o755);
        assert!(files[3].root);
    }

    #[test]
    fn rejects_bad_entries() {
        let repo = repo();
        let parse = |entry: &str| expand_toml(repo.path(), &format!("[[files]]\n{entry}"));

        assert!(parse("source = \"../etc\"\ntarget = \"/x\"").is_err());
        assert!(parse("source = \"script\"\ntarget = \"relative\"").is_err());
        assert!(parse("source = \"missing\"\ntarget = \"/x\"").is_err());
        assert!(parse("source = \"script\"\ntarget = \"/x\"\nmode = \"9\"").is_err());
        assert!(parse("source = \"script\"\ntarget = \"/x\"\ntypo = 1").is_err());
    }

    #[test]
    fn rejects_newer_versions() {
        assert!(check_version(SUPPORTED_VERSION).is_ok());
        let err = check_version(SUPPORTED_VERSION + 1).unwrap_err();
        assert!(err.to_string().contains("Update solo-cli"));
    }
}
