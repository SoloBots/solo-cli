//! `solo install`: add a `solo` alias for the release build to `~/.bashrc`.

use std::fs;
use std::io::{self, Write as _};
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
    write_atomically(&rc, &new).with_context(|| format!("failed to write {}", rc.display()))?;
    println!("✅ Added to {}:\n  {line}", rc.display());
    println!(
        "Run `source {}` or open a new terminal to use it.",
        rc.display()
    );
    Ok(())
}

/// Writes through a temporary file next to the target, so a failed write never
/// leaves a half written startup file. Follows a symlinked `rc` to the file it
/// points at and keeps that file's permissions.
fn write_atomically(rc: &Path, text: &str) -> Result<()> {
    let target = match fs::canonicalize(rc) {
        Ok(target) => target,
        // A symlink to a missing file would be replaced by a regular file.
        Err(err) if err.kind() == io::ErrorKind::NotFound && fs::symlink_metadata(rc).is_ok() => {
            bail!("{} is a symlink to a missing file", rc.display())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => rc.to_path_buf(),
        Err(err) => return Err(err.into()),
    };
    let dir = match target.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(text.as_bytes())?;
    temp.as_file().sync_all()?;
    if let Ok(meta) = fs::metadata(&target) {
        fs::set_permissions(temp.path(), meta.permissions())?;
    }
    temp.persist(&target)?;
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

/// The alias value is itself a command that bash splits again when the alias
/// expands, so the path is quoted twice: once as a command word, and that
/// command once more as the value of the assignment.
fn alias_line(binary: &Path) -> String {
    let command = shell_quote(&binary.to_string_lossy());
    format!("alias solo={}", shell_quote(&command))
}

/// Quotes `word` for a POSIX shell. Plain paths stay unquoted for readability.
fn shell_quote(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%,".contains(c));
    if plain {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// Puts `line` in place of the first existing `alias solo=` and drops any
/// others, or appends it with a marker comment if there is none.
fn with_alias(text: &str, line: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    let mut replaced = false;
    for current in text.lines() {
        if current.trim() == line || is_solo_alias(current) {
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

/// A line that is only `alias solo=<value>`. Lines that may hold more, like
/// `alias solo=x; fi` or `alias solo=x;fi`, are left alone so the rest of the
/// line survives; the alias appended at the end of the file then wins because
/// it comes later. Any shell operator character counts as "more", even inside
/// quotes, to stay on the safe side.
fn is_solo_alias(line: &str) -> bool {
    line.trim_start().starts_with("alias solo=")
        && !line.contains(|c| ";&|<>()`#\n".contains(c))
        && shlex::split(line).is_some_and(|words| words.len() == 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &str = "alias solo=/home/robot/solo-cli/target/release/solo";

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
    fn keeps_lines_with_more_commands() {
        let old = "if true; then alias solo='/old'; fi\nalias solo=/old; echo hi\nalias solo=/old;fi\nalias solo=/old&&x\n";
        assert_eq!(with_alias(old, LINE), format!("{old}\n{MARKER}\n{LINE}\n"));
    }

    #[test]
    fn replaces_its_own_line_even_with_operators_in_the_path() {
        let line = alias_line(Path::new("/odd;dir/solo"));
        let once = with_alias("", &line);
        assert_eq!(with_alias(&once, &line), once);
    }

    #[test]
    fn quotes_paths() {
        assert_eq!(alias_line(Path::new("/opt/solo")), "alias solo=/opt/solo");
        assert_eq!(
            alias_line(Path::new("/a b/solo")),
            r"alias solo=''\''/a b/solo'\'''"
        );
    }

    /// Defines the alias in bash and runs it, for paths that need quoting.
    #[cfg(unix)]
    #[test]
    fn alias_runs_in_bash() {
        use std::os::unix::fs::PermissionsExt as _;
        if which::which("bash").is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        for name in ["plain", "with space", "o'neil", "a\"b$c"] {
            let folder = dir.path().join(name);
            fs::create_dir(&folder).unwrap();
            let binary = folder.join("solo");
            fs::write(&binary, "#!/bin/sh\necho ran \"$@\"\n").unwrap();
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
            let script = format!(
                "shopt -s expand_aliases\n{}\nsolo ok\n",
                alias_line(&binary)
            );
            let out = std::process::Command::new("bash")
                .args(["-c", &script])
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                "ran ok\n",
                "path {name}"
            );
        }
    }

    #[test]
    fn writes_through_symlinks_and_keeps_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        fs::write(&real, "old\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            write_atomically(&link, "new\n").unwrap();
            assert!(
                fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(
                fs::metadata(&real).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        #[cfg(not(unix))]
        write_atomically(&real, "new\n").unwrap();
        #[cfg(unix)]
        {
            let dangling = dir.path().join("dangling");
            std::os::unix::fs::symlink(dir.path().join("missing"), &dangling).unwrap();
            assert!(write_atomically(&dangling, "x\n").is_err());
            assert!(
                fs::symlink_metadata(&dangling)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
        }
        assert_eq!(fs::read_to_string(&real).unwrap(), "new\n");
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
