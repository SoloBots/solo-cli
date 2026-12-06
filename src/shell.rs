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
    // shlex follows POSIX rules, where `\` escapes the next character. On Windows that
    // would mangle paths like `C:\Users\robot`, so treat backslashes literally there.
    if cfg!(windows) {
        shlex::split(&line.replace('\\', "\\\\"))
    } else {
        shlex::split(line)
    }
}

fn is_exit(words: &[String]) -> bool {
    matches!(words.first().map(String::as_str), Some("exit" | "quit"))
}
