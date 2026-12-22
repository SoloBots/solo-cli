//! `solo config`: inspect the saved configuration.

use std::collections::BTreeMap;
use std::fmt::Write;

use anyhow::Result;
use clap::Subcommand;

use crate::config::Config;
use crate::ml::mlflow::{PASSWORD_ENV, URI_ENV, USERNAME_ENV};
use crate::repos;

/// What a job needs to log to an MLflow server with a login.
const MLFLOW_VARS: [&str; 3] = [URI_ENV, USERNAME_ENV, PASSWORD_ENV];

#[derive(Subcommand, Debug, Clone, Copy, Default)]
pub enum ConfigCommand {
    /// Print the workspace, repositories and which env vars are set (default)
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
    println!();
    print!("{}", hpc_env_table(config));
    println!();
    print!(
        "{}",
        local_env_table(&config.local.env, |name| std::env::var_os(name).is_some())
    );
    Ok(())
}

/// The variables of `[hpc.env]` by name, never with their values, and a warning for every
/// MLflow variable that is missing.
fn hpc_env_table(config: &Config) -> String {
    let mut out = "Cluster env vars, [hpc.env] (for every job):\n".to_owned();
    let Some(hpc) = &config.hpc else {
        out.push_str("  – the cluster is not set up, run `solo ml setup`\n");
        return out;
    };
    let is_set = |name: &str| hpc.env.get(name).is_some_and(|v| !v.trim().is_empty());
    let others = hpc.env.keys().map(String::as_str);
    let names: Vec<&str> = MLFLOW_VARS
        .into_iter()
        .chain(others.filter(|name| !MLFLOW_VARS.contains(name)))
        .collect();
    let width = names.iter().map(|name| name.len()).max().unwrap_or(0);
    for name in names {
        let state = match (is_set(name), MLFLOW_VARS.contains(&name)) {
            (true, _) => "✅ set",
            (false, true) => "⚠️  not set",
            (false, false) => "– empty",
        };
        let _ = writeln!(out, "  {name:width$}  {state}");
    }
    if !is_set(URI_ENV) {
        let _ = writeln!(
            out,
            "  Without {URI_ENV}, jobs only log to their run folder. Set it with `solo ml setup`."
        );
    }
    if !is_set(USERNAME_ENV) || !is_set(PASSWORD_ENV) {
        out.push_str(
            "  If MLflow needs a login, put it in ~/.config/solo-ml/env on the cluster.\n  \
             solo can't see that file here, `solo ml check` tells you if it exists.\n",
        );
    }
    if is_set(PASSWORD_ENV) {
        let _ = writeln!(
            out,
            "  ⚠️  {PASSWORD_ENV} is written into every job script, which is also saved to\n  \
             MLflow. Move it to ~/.config/solo-ml/env on the cluster."
        );
    }
    out
}

/// The variables of `[local.env]` by name, never with their values.
fn local_env_table(env: &BTreeMap<String, String>, in_shell: impl Fn(&str) -> bool) -> String {
    let mut out =
        "Local env vars, [local.env] (for `solo ml promote` and `solo ml run --local`):\n"
            .to_owned();
    if env.is_empty() {
        out.push_str("  – none\n");
    }
    let width = env.keys().map(String::len).max().unwrap_or(0);
    for (name, value) in env {
        let state = if in_shell(name) {
            "✅ set, but your shell sets it too and wins"
        } else if value.trim().is_empty() {
            "– empty"
        } else {
            "✅ set"
        };
        let _ = writeln!(out, "  {name:width$}  {state}");
    }
    out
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

#[cfg(test)]
mod tests {
    use super::*;

    fn with_hpc_env(env: &str) -> Config {
        toml::from_str(&format!(
            "[hpc]\nhost = \"h\"\nuser = \"u\"\nroot = \"/r\"\n[hpc.env]\n{env}"
        ))
        .unwrap()
    }

    fn line<'a>(table: &'a str, name: &str) -> &'a str {
        table
            .lines()
            .find(|l| l.trim_start().starts_with(name))
            .unwrap()
    }

    #[test]
    fn hpc_env_shows_names_and_warns_about_missing_mlflow_vars() {
        let table = hpc_env_table(&with_hpc_env(
            "MLFLOW_TRACKING_URI = \"https://secret-host\"\nMLFLOW_TRACKING_USERNAME = \"\"\n\
             WANDB_MODE = \"hidden\"",
        ));
        assert!(line(&table, URI_ENV).ends_with("✅ set"));
        assert!(line(&table, USERNAME_ENV).ends_with("⚠️  not set"));
        assert!(line(&table, PASSWORD_ENV).ends_with("⚠️  not set"));
        assert!(line(&table, "WANDB_MODE").ends_with("✅ set"));
        assert!(!table.contains("secret-host") && !table.contains("hidden"));
    }

    #[test]
    fn hpc_env_warns_about_a_password_in_the_config() {
        let table = hpc_env_table(&with_hpc_env(
            "MLFLOW_TRACKING_URI = \"u\"\nMLFLOW_TRACKING_USERNAME = \"me\"\n\
             MLFLOW_TRACKING_PASSWORD = \"hunter2\"",
        ));
        assert!(!table.contains("not set") && !table.contains("hunter2"));
        assert!(table.contains("written into every job script"));
    }

    #[test]
    fn hpc_env_without_a_cluster_points_to_setup() {
        assert!(hpc_env_table(&Config::default()).contains("solo ml setup"));
    }

    #[test]
    fn local_env_shows_names_and_what_the_shell_overrides() {
        let env = BTreeMap::from([
            ("HF_TOKEN".to_owned(), "hunter2".to_owned()),
            ("OTHER".to_owned(), "hunter3".to_owned()),
        ]);
        let table = local_env_table(&env, |name| name == "OTHER");
        assert!(line(&table, "HF_TOKEN").ends_with("✅ set"));
        assert!(line(&table, "OTHER").ends_with("wins"));
        assert!(!table.contains("hunter"));
        assert!(local_env_table(&BTreeMap::new(), |_| false).contains("none"));
    }
}
