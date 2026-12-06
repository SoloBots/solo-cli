//! Terminal user interface helpers.

pub mod folder_picker;

use std::io::IsTerminal;

use dialoguer::{Input, Password};

/// True when both stdin and stdout are attached to a terminal, so prompts can be shown.
pub fn is_interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// Asks for a line of text. An empty answer (or a cancelled prompt) returns `None`.
pub fn input(prompt: &str) -> Option<String> {
    Input::<String>::new()
        .with_prompt(prompt)
        .allow_empty(true)
        .interact_text()
        .ok()
        .map(|answer| answer.trim().to_owned())
        .filter(|answer| !answer.is_empty())
}

/// Asks for a password without echoing it. A cancelled prompt returns `None`.
pub fn password(prompt: &str) -> Option<String> {
    Password::new().with_prompt(prompt).interact().ok()
}
