//! `solo`, the SoloBots command line hub.

mod commands;
mod config;
mod repos;
mod shell;
mod ui;

use std::process::ExitCode;

use clap::Parser;

use commands::Cli;
use shell::Mode;

fn main() -> ExitCode {
    let cli = Cli::parse();

    let result = match cli.command {
        Some(command) => commands::run(command, &mut Mode::Main).map(|_| ()),
        None => shell::run(),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("❌ {err:#}");
            ExitCode::FAILURE
        }
    }
}
