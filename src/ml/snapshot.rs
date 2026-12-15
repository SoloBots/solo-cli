//! Packs the files of a solo-ml checkout into a `.tar.gz` for one run.
//!
//! The file list comes from git (tracked files plus new files that are not ignored), so
//! `.gitignore` decides what is left out and uncommitted changes are included. The task's
//! `[files] exclude` patterns remove more on top, and its `[files] include` paths bring
//! back files that `.gitignore` hides (a dataset that must not end up in git).

use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};
use flate2::Compression;
use flate2::write::GzEncoder;
use globset::{Glob, GlobSet, GlobSetBuilder};

use crate::interrupt;
use crate::repos;

/// The files of one run, packed and ready to upload.
pub struct Snapshot {
    pub files: Vec<String>,
    pub archive: Vec<u8>,
    /// Short commit hash, with `-dirty` when there are uncommitted changes.
    pub git_sha: String,
}

/// Folder that `solo ml pull` downloads into by default. Never uploaded.
pub const PULLED_DIR: &str = "pulled";

/// Lists the files git knows about in `repo` plus the ignored files below `include`
/// (paths from the repository root), minus `exclude`, and packs them.
pub fn create(repo: &Path, exclude: &[String], include: &[String]) -> Result<Snapshot> {
    let filter = ExcludeFilter::new(exclude)?;
    let mut listed = git_files(repo, &[])?;
    if !include.is_empty() {
        // Without paths this would list every ignored file (.venv, caches, ...).
        listed.extend(git_files(repo, include)?);
    }
    let mut files = Vec::new();
    for path in listed {
        if path.split('/').next() == Some(PULLED_DIR) || filter.is_excluded(&path) {
            continue;
        }
        // A tracked folder replaced by a symlink would make us read files outside the repo.
        if let Some(dir) = symlinked_parent(repo, &path)? {
            bail!("cannot upload {path}: its folder {dir} is a symlink");
        }
        // Tracked files that were deleted locally are still listed by git.
        match fs::symlink_metadata(repo.join(&path)) {
            Ok(meta) if meta.is_file() || meta.file_type().is_symlink() => files.push(path),
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err).with_context(|| format!("could not read {path}")),
        }
    }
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

/// The first parent folder of `path` (inside `repo`) that is a symlink, if any.
fn symlinked_parent(repo: &Path, path: &str) -> Result<Option<String>> {
    let mut parts: Vec<&str> = path.split('/').collect();
    parts.pop();
    let mut dir = String::new();
    for part in parts {
        if !dir.is_empty() {
            dir.push('/');
        }
        dir.push_str(part);
        match fs::symlink_metadata(repo.join(&dir)) {
            Ok(meta) if meta.file_type().is_symlink() => return Ok(Some(dir)),
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err).with_context(|| format!("could not read {dir}")),
        }
    }
    Ok(None)
}

/// Without `ignored_below`: tracked files plus new files that are not ignored. With it:
/// the untracked files below those paths that `.gitignore` hides. Exactly as git names them.
fn git_files(repo: &Path, ignored_below: &[String]) -> Result<Vec<String>> {
    let mut command = std::process::Command::new("git");
    command.arg("-C").arg(repo).args(["ls-files", "-z"]);
    if ignored_below.is_empty() {
        command.args(["--cached", "--others", "--exclude-standard"]);
    } else {
        command.args(["--others", "--ignored", "--exclude-standard", "--"]);
        // `:(literal)` so names with `*` or `[` are not read as patterns.
        command.args(ignored_below.iter().map(|path| format!(":(literal){path}")));
    }
    let output = command
        .output()
        .context("failed to run git, is it installed?")?;
    if !output.status.success() {
        bail!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| {
            String::from_utf8(name.to_vec()).map_err(|_| {
                anyhow::anyhow!(
                    "cannot upload `{}`: file names must be valid UTF-8",
                    String::from_utf8_lossy(name)
                )
            })
        })
        .collect()
}

/// Short commit of the checkout, with `-dirty` if it has uncommitted changes.
pub fn git_sha(repo: &Path) -> Result<String> {
    let sha = repos::git_output(repo, &["rev-parse", "--short=8", "HEAD"])
        .unwrap_or_else(|_| "nocommit".to_owned());
    let dirty = !repos::git_output(repo, &["status", "--porcelain"])?.is_empty();
    Ok(if dirty { format!("{sha}-dirty") } else { sha })
}

fn pack(repo: &Path, files: &[String]) -> Result<Vec<u8>> {
    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    builder.mode(tar::HeaderMode::Deterministic);
    for file in files {
        // Large checkouts take a while; let Ctrl+C in the session stop here.
        if interrupt::pressed() {
            bail!("interrupted");
        }
        let path = repo.join(file);
        let metadata = fs::symlink_metadata(&path)
            .with_context(|| format!("could not read {}", path.display()))?;
        let mut header = tar::Header::new_gnu();
        header.set_mtime(0);
        if metadata.file_type().is_symlink() {
            // Keep links as links (like git does), never upload what they point to.
            let target = fs::read_link(&path)
                .with_context(|| format!("could not read link {}", path.display()))?;
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            builder
                .append_link(&mut header, file, &target)
                .with_context(|| format!("could not pack link {file}"))?;
            continue;
        }
        // Read the whole file first so the size in the header always matches the data.
        let data = fs::read(&path).with_context(|| format!("could not read {}", path.display()))?;
        header.set_size(data.len() as u64);
        header.set_mode(if is_executable(&metadata) {
            0o755
        } else {
            0o644
        });
        builder
            .append_data(&mut header, file, data.as_slice())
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
        fs::create_dir_all(root.join("pulled/a")).unwrap();
        fs::write(root.join("pulled/a/train.log"), "old run").unwrap();
        fs::write(root.join(" spaced.txt"), "x").unwrap();
        fs::write(root.join("outside.txt"), "secret").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/hostname", root.join("tasks/a/link")).unwrap();

        let snapshot = create(root, &patterns(&["*.pt"]), &[]).unwrap();
        let mut expected = vec![
            " spaced.txt",
            ".gitignore",
            "outside.txt",
            "tasks/a/new.py",
            "tasks/a/train.py",
        ];
        if cfg!(unix) {
            expected.insert(3, "tasks/a/link");
        }
        assert_eq!(snapshot.files, expected);
        assert!(snapshot.git_sha.ends_with("-dirty"));

        let mut archive =
            tar::Archive::new(flate2::read::GzDecoder::new(snapshot.archive.as_slice()));
        let mut names = Vec::new();
        for entry in archive.entries().unwrap() {
            let entry = entry.unwrap();
            let name = entry.path().unwrap().display().to_string();
            if name == "tasks/a/link" {
                assert_eq!(entry.header().entry_type(), tar::EntryType::Symlink);
                assert_eq!(entry.size(), 0, "the link target is not packed");
            }
            names.push(name);
        }
        assert_eq!(names, snapshot.files);
    }

    #[test]
    fn include_uploads_ignored_files_below_the_given_paths_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"]);
        fs::write(root.join(".gitignore"), "dataset/\n.venv/\n").unwrap();
        fs::create_dir_all(root.join("tasks/a/dataset/sub")).unwrap();
        fs::create_dir_all(root.join("tasks/a/.venv")).unwrap();
        fs::create_dir_all(root.join("tasks/b/dataset")).unwrap();
        fs::write(root.join("tasks/a/train.py"), "print(1)\n").unwrap();
        fs::write(root.join("tasks/a/dataset/1.jpg"), "img").unwrap();
        fs::write(root.join("tasks/a/dataset/sub/2.png"), "img").unwrap();
        fs::write(root.join("tasks/a/dataset/old.pt"), "w").unwrap();
        fs::write(root.join("tasks/a/.venv/x.py"), "x").unwrap();
        fs::write(root.join("tasks/b/dataset/3.jpg"), "img").unwrap();

        let without = create(root, &[], &[]).unwrap();
        assert_eq!(without.files, vec![".gitignore", "tasks/a/train.py"]);

        let with = create(
            root,
            &patterns(&["*.pt"]),
            &patterns(&["tasks/a/dataset", "tasks/a/missing"]),
        )
        .unwrap();
        assert_eq!(
            with.files,
            vec![
                ".gitignore",
                "tasks/a/dataset/1.jpg",
                "tasks/a/dataset/sub/2.png",
                "tasks/a/train.py",
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_tracked_files_behind_a_symlinked_folder() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"]);
        fs::create_dir_all(root.join("tracked")).unwrap();
        fs::write(root.join("tracked/file.txt"), "original").unwrap();
        git(root, &["add", "."]);
        fs::remove_dir_all(root.join("tracked")).unwrap();
        fs::write(outside.path().join("file.txt"), "outside").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("tracked")).unwrap();

        let err = create(root, &[], &[])
            .err()
            .expect("must refuse")
            .to_string();
        assert!(err.contains("tracked is a symlink"), "{err}");
    }
}
