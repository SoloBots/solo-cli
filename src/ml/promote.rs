//! `solo ml promote`: pins a trained policy in solo-core, where the simulator and the
//! robot read it from.
//!
//! The policy goes to `<solo-core>/models/<name>/policy.onnx`, next to a
//! `provenance.toml` that says which run it comes from. The policy is downloaded from
//! the run in MLflow. Nothing reads MLflow at run time: what a simulator or a robot runs
//! is the file that is checked in.

use anyhow::{Context, Result, bail};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::is_safe_name;
use super::mlflow::{Client, Run, Target};
use super::runs::{MARKER_FILE, Marker};

pub const MODELS_DIR: &str = "models";
pub const POLICY_FILE: &str = "policy.onnx";
pub const PROVENANCE_FILE: &str = "provenance.toml";
/// Where the training jobs log the final policy in their MLflow run.
pub const POLICY_ARTIFACT: &str = "policy/policy.onnx";

/// Where a promoted policy came from, written next to it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Provenance {
    /// `solo ml promote` time, `YYYYMMDD-HHMMSS` UTC.
    pub promoted: String,
    pub sha256: String,
    /// The run's task and solo run id, or empty for a file given with `--file`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub task: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub run_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mlflow_run_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub job_id: String,
    /// solo-ml commit the run trained with.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub solo_ml_commit: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub command: String,
    /// The artifact as an MLflow URI, or the local file given with `--file`.
    pub source: String,
}

impl Provenance {
    pub fn for_run(policy: &RunPolicy, promoted: String) -> Self {
        let run = &policy.run;
        Self {
            promoted,
            sha256: sha256(&policy.bytes),
            task: run.task().to_owned(),
            run_id: run.solo_id().to_owned(),
            mlflow_run_id: run.id.clone(),
            job_id: run.tag("solo.slurm_job_id").to_owned(),
            solo_ml_commit: run.tag("solo.git_sha").to_owned(),
            command: policy.command.clone(),
            source: format!("runs:/{}/{POLICY_ARTIFACT}", run.id),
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

/// A run's final policy, downloaded from MLflow.
#[derive(Debug)]
pub struct RunPolicy {
    pub run: Run,
    pub bytes: Vec<u8>,
    /// The training command, or empty if the run did not log it.
    pub command: String,
}

/// Finds the run in MLflow and downloads its policy. Blocks until that is done.
pub fn fetch(client: &Client, target: &Target) -> Result<RunPolicy> {
    let run = client.find_run(target)?;
    println!(
        "⬇️  Downloading {POLICY_ARTIFACT} of {} from MLflow",
        run.title()
    );
    let bytes = client.artifact(&run, POLICY_ARTIFACT)?.with_context(|| {
        let why = if run.status == "RUNNING" {
            "It is still running, and the policy is logged when training ends."
        } else {
            "Only RL tasks log one, when their training ends."
        };
        format!("{} has no {POLICY_ARTIFACT} in MLflow. {why}", run.title())
    })?;
    // The job saves solo's marker file to MLflow when it ends (not before Dec 2026).
    let command = client
        .artifact(&run, &format!("job/{MARKER_FILE}"))?
        .and_then(|marker| toml::from_slice::<Marker>(&marker).ok())
        .map(|marker| marker.command)
        .unwrap_or_default();
    Ok(RunPolicy {
        run,
        bytes,
        command,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provenance_names_the_run() {
        let policy = RunPolicy {
            run: Run::for_test(
                "f411b017b522408997a9f3777bcb4fc9",
                &[
                    ("solo.task", "rl-k1-walk"),
                    ("solo.run_id", "20261217-120000-abc"),
                    ("solo.git_sha", "abc12345"),
                    ("solo.slurm_job_id", "42"),
                ],
            ),
            bytes: b"abc".to_vec(),
            command: "python train.py".into(),
        };
        let text = Provenance::for_run(&policy, "20261217-130000".into())
            .to_toml()
            .unwrap();
        assert!(text.starts_with("# Written by `solo ml promote`"));
        for line in [
            "task = \"rl-k1-walk\"",
            "run_id = \"20261217-120000-abc\"",
            "mlflow_run_id = \"f411b017b522408997a9f3777bcb4fc9\"",
            "job_id = \"42\"",
            "solo_ml_commit = \"abc12345\"",
            "command = \"python train.py\"",
            "source = \"runs:/f411b017b522408997a9f3777bcb4fc9/policy/policy.onnx\"",
            "sha256 = \"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\"",
        ] {
            assert!(text.contains(line), "{line} is missing in:\n{text}");
        }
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
