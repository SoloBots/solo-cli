//! `solo config`: inspect the saved configuration.

use anyhow::Result;
use clap::Subcommand;

use crate::config::Config;
use crate::repos;

#[derive(Subcommand, Debug, Clone, Copy, Default)]
pub enum ConfigCommand {
    /// Print the workspace and every registered repository (default)
    #[default]
    Show,
    /// Print the path of the config file
    Path,
}

pub fn run(command: ConfigCommand) -> Result<()> {
    match command {
        ConfigCommand::Path => println!("{}", Config::path()?.display()),
        ConfigCommand::Show => show(&Config::load()?)?,
    }
    Ok(())
}

fn show(config: &Config) -> Result<()> {
    println!("Config file: {}", Config::path()?.display());
    match &config.workspace {
        Some(workspace) => println!("Workspace:   {}", workspace.display()),
        None => println!("Workspace:   (not set)"),
    }
    println!();
    print_repo_table(config);
    Ok(())
}

/// Prints one line per known repository with its registered path and status.
pub fn print_repo_table(config: &Config) {
    let width = repos::REPOS
        .iter()
        .map(|repo| repo.name.len())
        .max()
        .unwrap_or(0);

    for repo in repos::REPOS {
        let line = match config.repo_path(repo.name) {
            None => "– not set up".to_owned(),
            Some(path) if !path.is_dir() => format!("⚠️  missing  {}", path.display()),
            Some(path) => format!("✅ {}", path.display()),
        };
        println!("  {:width$}  {line}", repo.name);
    }

    // Repositories that were registered but are no longer known to this version of solo.
    for (name, path) in &config.repos {
        if repos::find(name).is_none() {
            println!(
                "  {name:width$}  ❔ {} (unknown repository)",
                path.display()
            );
        }
    }
}
