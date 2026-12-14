//! Interactive `solo>` session, started when `solo` runs without arguments.

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use rustyline::error::ReadlineError;
use rustyline::{Config as EditorConfig, DefaultEditor};

use crate::commands::{self, Cli, Flow};
use crate::config::Config;
use crate::interrupt;

/// File next to the config that keeps the prompt history between sessions.
const HISTORY_FILE_NAME: &str = "history";
/// How many lines of history to keep.
const HISTORY_SIZE: usize = 1000;

/// Which command group the prompt is in. Commands typed in a mode are
/// prefixed with that group, so `status` in core mode runs `core status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Main,
    Core,
}

impl Mode {
    fn prompt(self) -> &'static str {
        match self {
            Mode::Main => "solo> ",
            Mode::Core => "solo (core)> ",
        }
    }

    fn prefix(self) -> Option<&'static str> {
        match self {
            Mode::Main => None,
            Mode::Core => Some("core"),
        }
    }
}

pub fn run(start: Mode) -> Result<()> {
    println!("Welcome to solo! Type `help` for commands, `exit` or Ctrl+D to leave.");
    let config = EditorConfig::builder()
        .max_history_size(HISTORY_SIZE)?
        .history_ignore_dups(true)?
        .auto_add_history(false)
        .build();
    let mut editor = DefaultEditor::with_config(config)?;
    let history = history_path();
    if let Some(path) = &history {
        // A missing file just means there is no history yet.
        let _ = editor.load_history(path);
    }
    // Ctrl+C stops the running command instead of the whole session.
    if let Err(err) = interrupt::install() {
        eprintln!("⚠️  could not catch Ctrl+C, it will end the session: {err}");
    }
    let mut mode = start;

    loop {
        let line = match editor.readline(mode.prompt()) {
            Ok(line) => line,
            // Ctrl+C at the prompt drops the line, like in bash.
            Err(ReadlineError::Interrupted) => continue,
            Err(ReadlineError::Eof) => break,
            Err(err) => return Err(err.into()),
        };
        // A Ctrl+C pressed during the last command must not stop the next one.
        interrupt::reset();
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        // `exit` stays out of the history, so Up after a restart brings back
        // the last real command.
        let leaving = split_words(line).is_some_and(|words| is_exit(&words));
        if !leaving {
            let _ = editor.add_history_entry(line);
            // Appending after every line keeps the history when the session is
            // killed and merges it with other sessions running at the same time.
            // It writes nothing when no entry is waiting to be saved.
            if let Some(path) = &history
                && let Err(err) = editor.append_history(path)
            {
                eprintln!("⚠️  could not save history to {}: {err}", path.display());
            }
        }

        let Some(words) = split_words(line) else {
            eprintln!("error: unmatched quote");
            continue;
        };
        // `exit` should always leave the session, even inside a mode.
        let in_mode = mode.prefix().filter(|_| !is_exit(&words));
        let args = std::iter::once("solo")
            .chain(in_mode)
            .chain(words.iter().map(String::as_str));

        match Cli::try_parse_from(args) {
            Ok(Cli {
                command: Some(command),
            }) => match commands::run(command, &mut mode) {
                Ok(Flow::Exit) => break,
                Ok(Flow::Continue) => {}
                Err(err) => eprintln!("❌ {err:#}"),
            },
            Ok(Cli { command: None }) => {}
            // Covers `help` and `--version` as well as real parse errors.
            Err(err) => {
                let _ = err.print();
            }
        }
    }
    println!("Goodbye!");
    Ok(())
}

/// Where the history is stored, creating its folder. `None` if there is no
/// usable config directory, in which case history only lasts for the session.
fn history_path() -> Option<PathBuf> {
    let dir = Config::dir().ok()?;
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(HISTORY_FILE_NAME);
    // Create the file without truncating it. rustyline creates a missing file
    // with a plain truncating create before it locks it, which could wipe what
    // another session just saved.
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&path)
        .ok()?;
    Some(path)
}

/// Splits a command line into words, honouring quotes.
fn split_words(line: &str) -> Option<Vec<String>> {
    if cfg!(windows) {
        split_literal_backslashes(line)
    } else {
        shlex::split(line)
    }
}

/// Splits on whitespace with `'` and `"` quoting, keeping every backslash as written.
/// shlex follows POSIX rules, where `\` escapes the next character, which would mangle
/// Windows paths like `C:\Users\robot`. Returns `None` on an unmatched quote.
fn split_literal_backslashes(line: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quote = None;

    for c in line.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                in_word = true;
            }
            (None, c) if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            (None, c) => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    if in_word {
        words.push(word);
    }
    Some(words)
}

fn is_exit(words: &[String]) -> bool {
    matches!(words.first().map(String::as_str), Some("exit" | "quit"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(line: &str) -> Vec<String> {
        split_literal_backslashes(line).expect("valid line")
    }

    #[test]
    fn keeps_unquoted_backslashes() {
        assert_eq!(
            split(r"init -w C:\Users\robot"),
            ["init", "-w", r"C:\Users\robot"]
        );
    }

    #[test]
    fn keeps_backslashes_in_quotes() {
        assert_eq!(
            split(r"init -w 'C:\Users\robot\solo bots'"),
            ["init", "-w", r"C:\Users\robot\solo bots"]
        );
        assert_eq!(
            split(r#"init -w "C:\Users\robot\solo bots""#),
            ["init", "-w", r"C:\Users\robot\solo bots"]
        );
    }

    #[test]
    fn handles_empty_quotes_and_errors() {
        assert_eq!(split(r#"a "" b"#), ["a", "", "b"]);
        assert!(split_literal_backslashes("a 'b").is_none());
    }
}
