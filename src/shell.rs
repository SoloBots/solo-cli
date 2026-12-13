//! Interactive `solo>` session, started when `solo` runs without arguments.

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use rustyline::error::ReadlineError;
use rustyline::{Config as EditorConfig, DefaultEditor};

use crate::commands::{self, Cli, Flow};
use crate::config::Config;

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
    let mut mode = start;

    loop {
        let line = match editor.readline(mode.prompt()) {
            Ok(line) => line,
            Err(ReadlineError::Interrupted | ReadlineError::Eof) => break,
            Err(err) => return Err(err.into()),
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        // `exit` stays out of the history, so Up after a restart brings back
        // the last real command.
        let leaving = matches!(line.split_whitespace().next(), Some("exit" | "quit"));
        if !leaving
            && editor.add_history_entry(line).unwrap_or(false)
            && let Some(path) = &history
        {
            // Appending after every line keeps the history when the session is
            // killed and merges it with other sessions running at the same time.
            if let Err(err) = editor.append_history(path) {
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
    Some(dir.join(HISTORY_FILE_NAME))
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
