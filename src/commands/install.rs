//! `solo install`: add a `solo` alias for the release build to `~/.bashrc`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Args;

/// Comment written above the alias, so people know where it came from.
const MARKER: &str = "# Added by `solo install`";

#[derive(Args, Debug, Clone)]
pub struct InstallArgs {
    /// Shell startup file to add the alias to [default: ~/.bashrc]
    #[arg(long, value_name = "FILE")]
    pub rc: Option<PathBuf>,
}

pub fn run(args: &InstallArgs) -> Result<()> {
    if cfg!(windows) {
        bail!(
            "`solo install` writes a bash alias; on Windows put solo.exe in a folder on your PATH instead"
        );
    }

    let binary = release_binary()?;
    let rc = match &args.rc {
        Some(rc) => rc.clone(),
        None => dirs::home_dir()
            .context("could not find your home directory, pass --rc to choose a file")?
            .join(".bashrc"),
    };

    let old = match fs::read_to_string(&rc) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err).with_context(|| format!("failed to read {}", rc.display())),
    };
    let line = alias_line(&binary);
    let new = with_alias(&old, &line);

    if new == old {
        println!("✅ {} already has {line}", rc.display());
        return Ok(());
    }
    fs::write(&rc, new).with_context(|| format!("failed to write {}", rc.display()))?;
    println!("✅ Added to {}:\n  {line}", rc.display());
    println!(
        "Run `source {}` or open a new terminal to use it.",
        rc.display()
    );
    Ok(())
}

/// The release build of the running binary. A debug build (`cargo run`) points
/// at `target/release/solo` next to it instead, so the alias never runs a slow
/// debug build.
fn release_binary() -> Result<PathBuf> {
    let exe = std::env::current_exe()
        .and_then(|exe| exe.canonicalize())
        .context("could not find the path of the running solo binary")?;
    let Some(target) = debug_target_dir(&exe) else {
        return Ok(exe);
    };
    let release = target
        .join("release")
        .join(exe.file_name().unwrap_or("solo".as_ref()));
    if !release.is_file() {
        bail!(
            "this is a debug build and there is no release build at {}.\n\
             Build one with `cargo build --release`, then run `cargo run --release -- install`",
            release.display()
        );
    }
    Ok(release)
}

/// For `<target>/debug/solo` returns `<target>`.
fn debug_target_dir(exe: &Path) -> Option<&Path> {
    let dir = exe.parent()?;
    (dir.file_name()? == "debug")
        .then(|| dir.parent())
        .flatten()
}

fn alias_line(binary: &Path) -> String {
    let path = binary.to_string_lossy().replace('\'', r"'\''");
    format!("alias solo='{path}'")
}

/// Puts `line` in place of the first existing `alias solo=` and drops any
/// others, or appends it with a marker comment if there is none.
fn with_alias(text: &str, line: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    let mut replaced = false;
    for current in text.lines() {
        if is_solo_alias(current) {
            if !replaced {
                lines.push(line);
                replaced = true;
            }
        } else {
            lines.push(current);
        }
    }
    if !replaced {
        if lines.last().is_some_and(|last| !last.trim().is_empty()) {
            lines.push("");
        }
        lines.push(MARKER);
        lines.push(line);
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

fn is_solo_alias(line: &str) -> bool {
    line.trim_start().starts_with("alias solo=")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &str = "alias solo='/home/robot/solo-cli/target/release/solo'";

    #[test]
    fn appends_to_a_file_without_alias() {
        assert_eq!(
            with_alias("export A=1\n", LINE),
            format!("export A=1\n\n{MARKER}\n{LINE}\n")
        );
        assert_eq!(with_alias("", LINE), format!("{MARKER}\n{LINE}\n"));
    }

    #[test]
    fn is_idempotent() {
        let once = with_alias("export A=1\n", LINE);
        assert_eq!(with_alias(&once, LINE), once);
    }

    #[test]
    fn replaces_an_old_alias_in_place() {
        let old = "a\nalias solo='/old/solo'\nb\n  alias solo=/older\n";
        assert_eq!(with_alias(old, LINE), format!("a\n{LINE}\nb\n"));
    }

    #[test]
    fn keeps_other_aliases() {
        let old = "alias solog='x'\n";
        assert_eq!(
            with_alias(old, LINE),
            format!("alias solog='x'\n\n{MARKER}\n{LINE}\n")
        );
    }

    #[test]
    fn quotes_paths() {
        assert_eq!(
            alias_line(Path::new("/home/o'neil/solo")),
            r"alias solo='/home/o'\''neil/solo'"
        );
    }

    #[test]
    fn finds_debug_builds() {
        assert_eq!(
            debug_target_dir(Path::new("/x/target/debug/solo")),
            Some(Path::new("/x/target"))
        );
        assert_eq!(debug_target_dir(Path::new("/x/target/release/solo")), None);
    }
}
