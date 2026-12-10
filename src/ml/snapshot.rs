//! Packs the files of a solo-ml checkout into a `.tar.gz` for one run.
//!
//! The file list comes from git (tracked files plus new files that are not ignored), so
//! `.gitignore` decides what is left out and uncommitted changes are included. The task's
//! `[files] exclude` patterns remove more on top.

use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};
use flate2::Compression;
use flate2::write::GzEncoder;
use globset::{Glob, GlobSet, GlobSetBuilder};

use crate::repos;

/// The files of one run, packed and ready to upload.
pub struct Snapshot {
    pub files: Vec<String>,
    pub archive: Vec<u8>,
    /// Short commit hash, with `-dirty` when there are uncommitted changes.
    pub git_sha: String,
}

/// Lists the files git knows about in `repo` (minus `exclude`) and packs them.
pub fn create(repo: &Path, exclude: &[String]) -> Result<Snapshot> {
    let listing = repos::git_output(
        repo,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    let filter = ExcludeFilter::new(exclude)?;
    let mut files: Vec<String> = listing
        .split('\0')
        .filter(|path| !path.is_empty())
        .filter(|path| !filter.is_excluded(path))
        // Tracked files that were deleted locally are still listed by git.
        .filter(|path| repo.join(path).is_file())
        .map(str::to_owned)
        .collect();
    files.sort();
    files.dedup();
    if files.is_empty() {
        bail!("no files to upload from {}", repo.display());
    }

    let archive = pack(repo, &files)?;
    Ok(Snapshot {
        files,
        archive,
        git_sha: git_sha(repo)?,
    })
}

fn git_sha(repo: &Path) -> Result<String> {
    let sha = repos::git_output(repo, &["rev-parse", "--short=8", "HEAD"])
        .unwrap_or_else(|_| "nocommit".to_owned());
    let dirty = !repos::git_output(repo, &["status", "--porcelain"])?.is_empty();
    Ok(if dirty { format!("{sha}-dirty") } else { sha })
}

fn pack(repo: &Path, files: &[String]) -> Result<Vec<u8>> {
    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    builder.mode(tar::HeaderMode::Deterministic);
    for file in files {
        let path = repo.join(file);
        let mut handle =
            fs::File::open(&path).with_context(|| format!("could not read {}", path.display()))?;
        let metadata = handle.metadata()?;
        let mut header = tar::Header::new_gnu();
        header.set_size(metadata.len());
        header.set_mode(if is_executable(&metadata) {
            0o755
        } else {
            0o644
        });
        header.set_mtime(0);
        builder
            .append_data(&mut header, file, &mut handle)
            .with_context(|| format!("could not pack {file}"))?;
    }
    let mut encoder = builder.into_inner()?;
    encoder.flush()?;
    Ok(encoder.finish()?)
}

#[cfg(unix)]
fn is_executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &fs::Metadata) -> bool {
    false
}

/// Gitignore-like matching: a pattern without `/` matches any path component
/// (`.venv`, `*.pt`), a pattern with `/` matches the path from the repository root.
struct ExcludeFilter {
    components: GlobSet,
    paths: GlobSet,
}

impl ExcludeFilter {
    fn new(patterns: &[String]) -> Result<Self> {
        let mut components = GlobSetBuilder::new();
        let mut paths = GlobSetBuilder::new();
        for pattern in patterns {
            let trimmed = pattern.trim_matches('/');
            if trimmed.is_empty() {
                continue;
            }
            let glob = Glob::new(trimmed)
                .with_context(|| format!("invalid exclude pattern `{pattern}`"))?;
            if trimmed.contains('/') {
                paths.add(glob);
                // Also exclude everything below a matching folder.
                paths.add(Glob::new(&format!("{trimmed}/**"))?);
            } else {
                components.add(glob);
            }
        }
        Ok(Self {
            components: components.build()?,
            paths: paths.build()?,
        })
    }

    fn is_excluded(&self, path: &str) -> bool {
        self.paths.is_match(path) || path.split('/').any(|part| self.components.is_match(part))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn patterns(list: &[&str]) -> Vec<String> {
        list.iter().map(|p| (*p).to_owned()).collect()
    }

    #[test]
    fn exclude_patterns_work_like_gitignore() {
        let filter =
            ExcludeFilter::new(&patterns(&[".venv", "*.pt", "tasks/big/data/", "/runs"])).unwrap();
        assert!(filter.is_excluded("tasks/a/.venv/lib/x.py"));
        assert!(filter.is_excluded("tasks/a/yolo11n.pt"));
        assert!(filter.is_excluded("tasks/big/data/img.png"));
        assert!(filter.is_excluded("runs/old/log"));
        assert!(
            filter.is_excluded("tasks/a/runs/x"),
            "plain names match anywhere"
        );
        assert!(!filter.is_excluded("tasks/a/train.py"));
        assert!(!filter.is_excluded("tasks/other/data/img.png"));
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn packs_tracked_and_new_files_but_not_ignored_ones() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"]);
        fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
        fs::create_dir_all(root.join("tasks/a")).unwrap();
        fs::write(root.join("tasks/a/train.py"), "print(1)\n").unwrap();
        fs::write(root.join("tasks/a/model.pt"), "weights").unwrap();
        fs::write(root.join("ignored.txt"), "x").unwrap();
        git(root, &["add", "."]);
        git(
            root,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
        fs::write(root.join("tasks/a/new.py"), "print(2)\n").unwrap();

        let snapshot = create(root, &patterns(&["*.pt"])).unwrap();
        assert_eq!(
            snapshot.files,
            vec![".gitignore", "tasks/a/new.py", "tasks/a/train.py"]
        );
        assert!(snapshot.git_sha.ends_with("-dirty"));

        let mut archive =
            tar::Archive::new(flate2::read::GzDecoder::new(snapshot.archive.as_slice()));
        let names: Vec<String> = archive
            .entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().display().to_string())
            .collect();
        assert_eq!(names, snapshot.files);
    }
}
