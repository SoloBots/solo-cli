//! `solo`, the SoloBots command line hub.

mod commands;
mod config;
mod interrupt;
mod ml;
mod repos;
mod robot;
mod shell;
mod ui;

use std::process::ExitCode;

use clap::Parser;

use commands::{Cli, Command};
use shell::Mode;

fn main() -> ExitCode {
    let cli = Cli::parse();

    let result = match cli.command {
        None => shell::run(Mode::Main),
        // `solo core` on its own opens an interactive session in core mode.
        Some(Command::Core { command: None }) => shell::run(Mode::Core),
        Some(command) => commands::run(command, &mut Mode::Main).map(|_| ()),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("❌ {err:#}");
            ExitCode::FAILURE
        }
    }
}
