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

use commands::Cli;

fn main() -> ExitCode {
    let cli = Cli::parse();

    let result = match cli.command {
        None => shell::run(),
        Some(command) => commands::run(command).map(|_| ()),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("❌ {err:#}");
            ExitCode::FAILURE
        }
    }
}
