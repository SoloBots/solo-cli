//! Sets `SOLO_VERSION`, the version `solo --version` prints, from `git describe`.
//!
//! - Built on a tag:              `v0.0.5`
//! - Built after a tag:           `v0.0.5-dev (3 commits after v0.0.5, abc1234)`
//! - Uncommitted changes:         `-dirty` / `, dirty` is added
//! - Git but no `v*` tag:       the Cargo.toml version and hash, e.g. `0.1.0 (abc1234)`
//! - No git, or the git repo is not solo-cli's own: the Cargo.toml version, e.g. `0.1.0`

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let pkg = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let own_repo = in_own_repo();
    let version = own_repo
        .then(|| {
            git_version().or_else(|| {
                git(&["rev-parse", "--short=7", "HEAD"]).map(|hash| format!("{pkg} ({hash})"))
            })
        })
        .flatten()
        .unwrap_or(pkg);
    println!("cargo:rustc-env=SOLO_VERSION={version}");

    println!("cargo:rerun-if-changed=build.rs");
    for path in ["src", "Cargo.toml", "Cargo.lock"] {
        println!("cargo:rerun-if-changed={path}");
    }
    if own_repo {
        // A new commit, checkout or tag changes the version, and an edit to any
        // tracked file changes the dirty flag.
        for path in git_paths().into_iter().chain(tracked_files()) {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

/// Whether git's repository is solo-cli's own, and not one that a source
/// archive was unpacked into.
fn in_own_repo() -> bool {
    let Some(top) = git(&["rev-parse", "--show-toplevel"]) else {
        return false;
    };
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    match (Path::new(&top).canonicalize(), manifest_dir.canonicalize()) {
        (Ok(top), Ok(manifest_dir)) => top == manifest_dir,
        _ => false,
    }
}

/// Every file git tracks in the working tree.
fn tracked_files() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    git(&["ls-files", "-z"])
        .map(|files| {
            files
                .split('\0')
                .filter(|file| !file.is_empty())
                // Missing files stay in the list: Cargo reruns the script while a
                // watched path is missing, so restoring the file clears `dirty`.
                .map(|file| root.join(file))
                .collect()
        })
        .unwrap_or_default()
}

/// Describes HEAD relative to the newest `v*` tag, or `None` without git or tags.
fn git_version() -> Option<String> {
    let described = git(&[
        "describe",
        "--tags",
        "--long",
        "--dirty",
        "--abbrev=7",
        "--match",
        "v[0-9]*",
    ])?;
    Some(format_describe(&described))
}

/// Turns `git describe --long --dirty` output (`v0.0.5-3-gabc1234[-dirty]`)
/// into the version string.
fn format_describe(described: &str) -> String {
    let (rest, dirty) = match described.strip_suffix("-dirty") {
        Some(rest) => (rest, true),
        None => (described, false),
    };
    // The tag itself may contain dashes (v1.0.0-beta), so split from the right.
    let mut parts = rest.rsplitn(3, '-');
    let (Some(hash), Some(count), Some(tag)) = (parts.next(), parts.next(), parts.next()) else {
        return described.to_string();
    };
    let hash = hash.strip_prefix('g').unwrap_or(hash);
    match count.parse::<u32>() {
        Ok(0) if dirty => format!("{tag}-dirty ({hash})"),
        Ok(0) => tag.to_string(),
        Ok(n) => {
            let commits = if n == 1 { "commit" } else { "commits" };
            let dirty = if dirty { ", dirty" } else { "" };
            format!("{tag}-dev ({n} {commits} after {tag}, {hash}{dirty})")
        }
        Err(_) => described.to_string(),
    }
}

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Git files whose changes mean the version may have changed.
fn git_paths() -> Vec<PathBuf> {
    let Some(git_dir) = git(&["rev-parse", "--absolute-git-dir"]).map(PathBuf::from) else {
        return Vec::new();
    };
    // In a worktree, refs live in the common dir and HEAD/index in the worktree's dir.
    let common = git(&["rev-parse", "--git-common-dir"])
        .map(|dir| absolute(&dir))
        .unwrap_or_else(|| git_dir.clone());
    let mut paths = vec![
        git_dir.join("HEAD"),
        git_dir.join("index"),
        common.join("packed-refs"),
        common.join("refs/tags"),
    ];
    if let Some(head_ref) = git(&["symbolic-ref", "-q", "HEAD"]) {
        paths.push(common.join(head_ref));
    }
    paths.into_iter().filter(|path| path.exists()).collect()
}

fn absolute(dir: &str) -> PathBuf {
    let path = Path::new(dir);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(path)
    }
}
