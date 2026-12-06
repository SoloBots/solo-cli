//! `solo core`: commands for the solo-core robot software.

use anyhow::Result;
use clap::Subcommand;

use crate::config::Config;
use crate::repos;
use crate::shell::Mode;

const CORE_REPO: &str = "solo-core";

#[derive(Subcommand, Debug, Clone)]
pub enum CoreCommand {
    /// Show where solo-core is checked out and its git state
    Status,
    /// Build solo-core for this machine
    CompileLocal,
    /// Cross compile solo-core for the robot
    CompileRobot,
    /// Leave core mode and return to the main prompt
    Back,
}

pub fn run(command: Option<CoreCommand>, mode: &mut Mode) -> Result<()> {
    match command {
        None => {
            println!("Entering core mode. Type `back` to return, `help` for commands.");
            *mode = Mode::Core;
        }
        Some(CoreCommand::Back) => *mode = Mode::Main,
        Some(CoreCommand::Status) => status()?,
        Some(CoreCommand::CompileLocal) => not_implemented("compile-local")?,
        Some(CoreCommand::CompileRobot) => not_implemented("compile-robot")?,
    }
    Ok(())
}

fn status() -> Result<()> {
    let config = Config::load()?;
    let path = config.require_repo(CORE_REPO)?;

    println!("📁 {CORE_REPO}: {}", path.display());
    let branch = repos::git_output(path, &["status", "--short", "--branch"])?;
    println!("🔀 {branch}");

    if repos::git_output(path, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_err() {
        println!("📝 No commits yet");
    } else {
        let last_commit = repos::git_output(path, &["log", "-1", "--format=%h %s (%cr)"])?;
        println!("📝 Last commit: {last_commit}");
    }
    Ok(())
}

fn not_implemented(command: &str) -> Result<()> {
    // Resolving the path already tells the user whether core is set up correctly.
    let config = Config::load()?;
    let path = config.require_repo(CORE_REPO)?;
    println!(
        "🚧 `core {command}` is not implemented yet. It will run in {}",
        path.display()
    );
    Ok(())
}
