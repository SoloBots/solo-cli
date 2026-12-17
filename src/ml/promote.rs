//! `solo ml promote`: pins a trained policy in solo-core, where the simulator and the
//! robot read it from.
//!
//! The policy goes to `<solo-core>/models/<name>/policy.onnx`, next to a
//! `provenance.toml` that says which run it comes from. Nothing reads MLflow at run
//! time: what a simulator or a robot runs is the file that is checked in.

use anyhow::{Result, bail};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::is_safe_name;
use super::runs::Run;

pub const MODELS_DIR: &str = "models";
pub const POLICY_FILE: &str = "policy.onnx";
pub const PROVENANCE_FILE: &str = "provenance.toml";

/// Where a promoted policy came from, written next to it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Provenance {
    /// `solo ml promote` time, `YYYYMMDD-HHMMSS` UTC.
    pub promoted: String,
    pub sha256: String,
    /// The run on the cluster, or empty for a file given with `--file`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub task: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub run_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub job_id: String,
    /// solo-ml commit the run trained with.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub solo_ml_commit: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub command: String,
    /// Path inside the run folder, or the local file given with `--file`.
    pub source: String,
}

impl Provenance {
    pub fn for_run(run: &Run, source: &str, bytes: &[u8], promoted: String) -> Self {
        let marker = run.marker.clone().unwrap_or_default();
        Self {
            promoted,
            sha256: sha256(bytes),
            task: run.task.clone(),
            run_id: run.run_id.clone(),
            job_id: marker.job_id,
            solo_ml_commit: marker.git_sha,
            command: marker.command,
            source: source.to_owned(),
        }
    }

    pub fn for_file(source: &str, bytes: &[u8], promoted: String) -> Self {
        Self {
            promoted,
            sha256: sha256(bytes),
            source: source.to_owned(),
            ..Self::default()
        }
    }

    pub fn to_toml(&self) -> Result<String> {
        Ok(format!(
            "# Written by `solo ml promote`: where {POLICY_FILE} in this folder comes from.\n{}",
            toml::to_string(self)?
        ))
    }
}

pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Checks the folder name under `models/`.
pub fn check_name(name: &str) -> Result<()> {
    if !is_safe_name(name) {
        bail!("`{name}` is not a usable model name: use letters, digits, `-`, `_` and `.`");
    }
    Ok(())
}

/// Picks the run's policy out of the `policy.onnx` files found in its folder (paths
/// relative to it). Training writes it to `logs/<run id>/`; any other single one is
/// taken too.
pub fn choose_policy<'a>(run_id: &str, found: &'a [String]) -> Result<&'a str> {
    let found: Vec<&String> = found.iter().filter(|p| !p.trim().is_empty()).collect();
    let own = format!("logs/{run_id}/{POLICY_FILE}");
    if let Some(path) = found.iter().find(|p| p.ends_with(&own)) {
        return Ok(path.as_str());
    }
    match found.as_slice() {
        [] => bail!(
            "the run has no {POLICY_FILE} (yet). If its folder was cleaned, download \
             policy/{POLICY_FILE} of the run from MLflow and use `solo ml promote --file`."
        ),
        [one] => Ok(one.as_str()),
        many => bail!(
            "the run has several {POLICY_FILE} files and none in logs/{run_id}/:\n  {}",
            many.iter()
                .map(|p| p.as_str())
                .collect::<Vec<_>>()
                .join("\n  ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ml::runs::Marker;

    #[test]
    fn the_runs_own_policy_wins() {
        let found = vec![
            "./tasks/rl-k1-walk/logs/old/policy.onnx".to_owned(),
            "./tasks/rl-k1-walk/logs/20261217-120000-abc/policy.onnx".to_owned(),
        ];
        assert_eq!(
            choose_policy("20261217-120000-abc", &found).unwrap(),
            "./tasks/rl-k1-walk/logs/20261217-120000-abc/policy.onnx"
        );
        assert_eq!(
            choose_policy("x", &found[..1]).unwrap(),
            "./tasks/rl-k1-walk/logs/old/policy.onnx"
        );
        let err = choose_policy("x", &found).unwrap_err().to_string();
        assert!(err.contains("several"), "{err}");
        let err = choose_policy("x", &[String::new()])
            .unwrap_err()
            .to_string();
        assert!(err.contains("--file"), "{err}");
    }

    #[test]
    fn provenance_names_the_run() {
        let run = Run {
            task: "rl-k1-walk".into(),
            run_id: "20261217-120000-abc".into(),
            marker: Some(Marker {
                job_id: "42".into(),
                git_sha: "abc12345".into(),
                command: "python train.py".into(),
                ..Marker::default()
            }),
        };
        let text =
            Provenance::for_run(&run, "logs/x/policy.onnx", b"abc", "20261217-130000".into())
                .to_toml()
                .unwrap();
        assert!(text.starts_with("# Written by `solo ml promote`"));
        assert!(text.contains("run_id = \"20261217-120000-abc\""));
        assert!(text.contains("solo_ml_commit = \"abc12345\""));
        assert!(text.contains(
            "sha256 = \"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\""
        ));
        let text = Provenance::for_file("policy.onnx", b"", "t".into())
            .to_toml()
            .unwrap();
        assert!(!text.contains("run_id"));
    }

    #[test]
    fn names_are_checked() {
        assert!(check_name("rl-k1-walk").is_ok());
        assert!(check_name("../core").is_err());
    }
}
