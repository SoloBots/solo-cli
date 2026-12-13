//! Command line definitions and dispatch.

pub mod config;
pub mod core;
pub mod gc;
pub mod init;
pub mod install;
pub mod ml;
pub mod robot;

use anyhow::Result;
use clap::{Parser, Subcommand};

use crate::shell::Mode;

#[derive(Parser, Debug)]
#[command(
    name = "solo",
    version,
    about = "Set up, develop and deploy SoloBots robots",
    long_about = "Set up, develop and deploy SoloBots robots.\n\n\
                  Run a command directly (`solo init`) or start `solo` without \
                  arguments for an interactive session."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum Command {
    /// Check dependencies, clone the team repositories and remember where they are
    Init(init::InitArgs),
    /// Add a `solo` alias for the release build to ~/.bashrc
    Install(install::InstallArgs),
    /// Work with the solo-core robot software (no subcommand opens a core session)
    Core {
        #[command(subcommand)]
        command: Option<core::CoreCommand>,
    },
    /// Set up and inspect robots over SSH
    Robot {
        #[command(subcommand)]
        command: robot::RobotCommand,
    },
    /// Train the solo-ml tasks on the HPC cluster with Slurm
    Ml {
        #[command(subcommand)]
        command: ml::MlCommand,
    },
    /// Listen for GameController packets and print the game state
    #[command(name = "gc", visible_alias = "gamecontroller")]
    Gc(gc::GcArgs),
    /// Show the saved configuration and where it is stored
    Config {
        #[command(subcommand)]
        command: Option<config::ConfigCommand>,
    },
    /// Leave the interactive session
    #[command(visible_alias = "quit")]
    Exit,
}

/// What the interactive session should do after a command finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Continue,
    Exit,
}

/// Runs one command. `mode` is the interactive session mode, which some commands switch.
pub fn run(command: Command, mode: &mut Mode) -> Result<Flow> {
    match command {
        Command::Init(args) => init::run(&args)?,
        Command::Install(args) => install::run(&args)?,
        Command::Core { command } => core::run(command, mode)?,
        Command::Robot { command } => robot::run(command)?,
        Command::Ml { command } => ml::run(command)?,
        Command::Gc(args) => gc::run(&args)?,
        Command::Config { command } => config::run(command.unwrap_or_default())?,
        Command::Exit => return Ok(Flow::Exit),
    }
    Ok(Flow::Continue)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }
}
