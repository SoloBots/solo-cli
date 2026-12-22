//! Training tasks from the solo-ml repository and their runs on the HPC cluster.
//!
//! * [`task`] finds `tasks/<name>/task.toml` files and renders their sbatch scripts.
//! * [`snapshot`] packs the files of a solo-ml checkout that a run needs.
//! * [`mlflow`] reads runs and their files from the MLflow server.
//! * [`promote`] pins a trained policy in solo-core.
//! * [`queue`] tells how busy a Slurm partition is and when it has room again.
//! * [`runs`] describes runs on the cluster and decides which ones `solo ml clean` removes.

pub mod mlflow;
pub mod promote;
pub mod queue;
pub mod runs;
pub mod snapshot;
pub mod task;

/// True if `name` is safe to use unquoted in paths and shell commands.
pub fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['.', '-'])
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// True if `path` is an absolute path that is safe to use unquoted in sbatch scripts.
pub fn is_safe_remote_path(path: &str) -> bool {
    path.starts_with('/')
        && !path.split('/').any(|part| part == "..")
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_paths() {
        assert!(is_safe_name("yolo-ball_dummy.v2"));
        assert!(!is_safe_name("../x"));
        assert!(!is_safe_name("-rf"));
        assert!(!is_safe_name("a b"));
        assert!(is_safe_remote_path("/lustre/informatik/me/solo-ml"));
        assert!(!is_safe_remote_path("relative/path"));
        assert!(!is_safe_remote_path("/lustre/../etc"));
        assert!(!is_safe_remote_path("/lustre/my dir"));
    }
}
