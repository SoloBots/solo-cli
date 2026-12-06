//! Interactive `solo>` session, started when `solo` runs without arguments.

use anyhow::Result;
use clap::Parser;
use rustyline::DefaultEditor;
use rustyline::error::ReadlineError;

use crate::commands::{self, Cli, Flow};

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
    let mut editor = DefaultEditor::new()?;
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
        let _ = editor.add_history_entry(line);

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
