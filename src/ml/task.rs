//! Training tasks: `tasks/<name>/task.toml` in the solo-ml repository.
//!
//! A task.toml looks like this (every table is optional):
//!
//! ```toml
//! description = "YOLO11n detection on coco8"
//! command = "python train.py --epochs 3"
//! template = "job.sbatch"          # own sbatch template, relative to the task folder
//!
//! [slurm]
//! time = "00:30:00"
//! gpus = 1
//!
//! [env]
//! MUJOCO_GL = "egl"
//!
//! [files]
//! exclude = ["checkpoints"]
//! include = ["dataset"]           # uploaded even though .gitignore hides it
//! results = ["segmentations"]     # `solo ml pull` puts these into the local task folder
//! ```
//!
//! `solo-ml.toml` at the repository root holds the defaults for every task in the same
//! format (without `description` and `command`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::is_safe_name;

/// Folder inside solo-ml that holds one folder per task.
pub const TASKS_DIR: &str = "tasks";
/// File that marks a folder as a task.
pub const TASK_FILE: &str = "task.toml";
/// Repository wide defaults.
pub const DEFAULTS_FILE: &str = "solo-ml.toml";

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SlurmFile {
    partition: Option<String>,
    time: Option<String>,
    gpus: Option<u32>,
    cpus: Option<u32>,
    mem: Option<String>,
    requeue: Option<bool>,
    extra: Option<Vec<String>>,
}

impl SlurmFile {
    /// Fills every field that `self` leaves open from `defaults`.
    fn or(self, defaults: SlurmFile) -> SlurmFile {
        SlurmFile {
            partition: self.partition.or(defaults.partition),
            time: self.time.or(defaults.time),
            gpus: self.gpus.or(defaults.gpus),
            cpus: self.cpus.or(defaults.cpus),
            mem: self.mem.or(defaults.mem),
            requeue: self.requeue.or(defaults.requeue),
            extra: self.extra.or(defaults.extra),
        }
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct FilesFile {
    exclude: Vec<String>,
    include: Vec<String>,
    results: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct DefaultsFile {
    template: Option<String>,
    slurm: SlurmFile,
    env: BTreeMap<String, String>,
    files: FilesFile,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskFile {
    #[serde(default)]
    description: Option<String>,
    command: String,
    #[serde(default)]
    template: Option<String>,
    #[serde(default)]
    slurm: SlurmFile,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    files: FilesFile,
}

/// Slurm resources of a task, after merging in the repository defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slurm {
    pub partition: String,
    pub time: String,
    pub gpus: u32,
    pub cpus: u32,
    pub mem: String,
    pub requeue: bool,
    pub extra: Vec<String>,
}

/// A training task with everything needed to submit it.
#[derive(Debug, Clone)]
pub struct Task {
    pub name: String,
    pub description: String,
    /// Command run with `uv run` inside the task folder.
    pub command: String,
    /// Task folder relative to the repository root, with `/` separators.
    pub dir: String,
    /// The sbatch template file.
    pub template: PathBuf,
    pub slurm: Slurm,
    pub env: BTreeMap<String, String>,
    /// Glob patterns of files never uploaded.
    pub exclude: Vec<String>,
    /// Files and folders (relative to the repository root, inside the task folder) that are
    /// uploaded even though `.gitignore` hides them, e.g. a local dataset.
    pub include: Vec<String>,
    /// Folders or files the job writes inside its task folder (relative to the repository
    /// root). `solo ml pull` downloads just these, into the local task folder.
    pub results: Vec<String>,
}

/// Every task in the repository, sorted by name. Broken task files are returned as errors
/// next to the good ones so one typo does not hide every other task.
pub fn discover(repo: &Path) -> Result<Vec<Result<Task>>> {
    let tasks_dir = repo.join(TASKS_DIR);
    let entries = fs::read_dir(&tasks_dir).with_context(|| {
        format!(
            "{} has no {TASKS_DIR}/ folder, is it a solo-ml checkout?",
            repo.display()
        )
    })?;
    let mut found: Vec<(String, Result<()>)> = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("could not list {}", tasks_dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        match entry.path().join(TASK_FILE).try_exists() {
            Ok(true) => found.push((name, Ok(()))),
            Ok(false) => {}
            Err(err) => found.push((
                name.clone(),
                Err(err).with_context(|| format!("could not look into {TASKS_DIR}/{name}")),
            )),
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found
        .into_iter()
        .map(|(name, ok)| ok.and_then(|()| load(repo, &name)))
        .collect())
}

/// Loads one task by name.
pub fn load(repo: &Path, name: &str) -> Result<Task> {
    if !is_safe_name(name) {
        bail!("`{name}` is not a valid task name (use letters, digits, `-`, `_` and `.`)");
    }
    if name.chars().all(|c| c.is_ascii_digit()) {
        bail!("task name `{name}` would be mistaken for a Slurm job id, add a letter");
    }
    let dir = repo.join(TASKS_DIR).join(name);
    let file = dir.join(TASK_FILE);
    if !file.is_file() {
        let known: Vec<String> = discover(repo)
            .map(|tasks| tasks.into_iter().flatten().map(|task| task.name).collect())
            .unwrap_or_default();
        bail!(
            "there is no task `{name}` (no {}). Known tasks: {}",
            file.display(),
            if known.is_empty() {
                "none".to_owned()
            } else {
                known.join(", ")
            }
        );
    }
    let defaults = load_defaults(repo)?;
    let text =
        fs::read_to_string(&file).with_context(|| format!("could not read {}", file.display()))?;
    let task: TaskFile =
        toml::from_str(&text).with_context(|| format!("invalid {}", file.display()))?;
    merge(repo, name, task, defaults).with_context(|| format!("invalid {}", file.display()))
}

fn load_defaults(repo: &Path) -> Result<DefaultsFile> {
    let path = repo.join(DEFAULTS_FILE);
    match fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("invalid {}", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(DefaultsFile::default()),
        Err(err) => Err(err).with_context(|| format!("could not read {}", path.display())),
    }
}

fn merge(repo: &Path, name: &str, task: TaskFile, defaults: DefaultsFile) -> Result<Task> {
    let dir = format!("{TASKS_DIR}/{name}");
    let template = match (&task.template, &defaults.template) {
        (Some(own), _) => repo.join(&dir).join(own),
        (None, Some(shared)) => repo.join(shared),
        (None, None) => bail!("no sbatch template: set `template` here or in {DEFAULTS_FILE}"),
    };

    let slurm = task.slurm.or(defaults.slurm);
    let slurm = Slurm {
        partition: slurm
            .partition
            .context("no Slurm partition: set [slurm] partition here or in solo-ml.toml")?,
        time: slurm.time.unwrap_or_else(|| "01:00:00".to_owned()),
        gpus: slurm.gpus.unwrap_or(1),
        cpus: slurm.cpus.unwrap_or(4),
        mem: slurm.mem.unwrap_or_else(|| "8G".to_owned()),
        requeue: slurm.requeue.unwrap_or(false),
        extra: slurm.extra.unwrap_or_default(),
    };
    for (key, value) in [
        ("partition", &slurm.partition),
        ("time", &slurm.time),
        ("mem", &slurm.mem),
    ] {
        if value.is_empty() || value.chars().any(char::is_whitespace) {
            bail!("[slurm] {key} = {value:?} must be one word");
        }
    }

    let mut env = defaults.env;
    env.extend(task.env);
    for key in env.keys() {
        check_env_name(key)?;
    }

    let mut exclude = defaults.files.exclude;
    exclude.extend(task.files.exclude);

    let task_paths = |key: &str, own: &[String], shared: &[String]| -> Result<Vec<String>> {
        let mut paths = Vec::new();
        for path in shared.iter().chain(own) {
            let full = format!("{dir}/{}", check_task_path(key, path)?);
            if !paths.contains(&full) {
                paths.push(full);
            }
        }
        Ok(paths)
    };
    let include = task_paths("include", &task.files.include, &defaults.files.include)?;
    let results = task_paths("results", &task.files.results, &defaults.files.results)?;

    if task.command.trim().is_empty() {
        bail!("`command` is empty");
    }

    Ok(Task {
        name: name.to_owned(),
        description: task.description.unwrap_or_default(),
        command: task.command.trim().to_owned(),
        dir,
        template,
        slurm,
        env,
        exclude,
        include,
        results,
    })
}

/// `[files] include` and `results` entries must stay inside the task folder.
fn check_task_path<'a>(key: &str, path: &'a str) -> Result<&'a str> {
    let clean = path.trim_start_matches("./").trim_end_matches('/');
    if clean.is_empty()
        || clean.starts_with('/')
        || clean.contains('\\')
        || clean
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        bail!("[files] {key} entry {path:?} must be a path inside the task folder");
    }
    Ok(clean)
}

/// Rejects names that are not valid shell variable names.
pub fn check_env_name(key: &str) -> Result<()> {
    let valid = key
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid {
        bail!("`{key}` is not a valid environment variable name");
    }
    Ok(())
}

/// Everything that varies between runs of a task, filled into its sbatch template.
#[derive(Debug, Clone)]
pub struct RunSettings<'a> {
    pub task: &'a Task,
    pub run_id: &'a str,
    pub run_dir: &'a str,
    pub root: &'a str,
    pub uv_cache_dir: &'a str,
    pub git_sha: &'a str,
    /// Command to run, i.e. the task command plus any extra arguments.
    pub command: &'a str,
    /// Variables exported in the job: config.toml [hpc.env] first, then the task's [env].
    pub env: BTreeMap<String, String>,
    pub slurm: Slurm,
}

/// Fills the `{{name}}` placeholders of an sbatch template. Unknown placeholders are an
/// error, so a typo never reaches Slurm.
pub fn render(template: &str, run: &RunSettings) -> Result<String> {
    let slurm = &run.slurm;
    let mut extra = Vec::new();
    if slurm.gpus > 0 {
        extra.push(format!("#SBATCH --gres=gpu:{}", slurm.gpus));
    }
    if slurm.requeue {
        extra.push("#SBATCH --requeue".to_owned());
    }
    extra.extend(slurm.extra.iter().map(|line| format!("#SBATCH {line}")));

    let exports: Vec<String> = run
        .env
        .iter()
        .map(|(key, value)| format!("export {key}={}", crate::robot::ssh::quote(value)))
        .collect();

    let values: BTreeMap<&str, String> = BTreeMap::from([
        ("task", run.task.name.clone()),
        ("task_dir", run.task.dir.clone()),
        ("job_name", run.task.name.clone()),
        ("run_id", run.run_id.to_owned()),
        ("run_dir", run.run_dir.to_owned()),
        ("root", run.root.to_owned()),
        ("uv_cache_dir", run.uv_cache_dir.to_owned()),
        ("git_sha", run.git_sha.to_owned()),
        ("command", run.command.to_owned()),
        ("partition", slurm.partition.clone()),
        ("time", slurm.time.clone()),
        ("gpus", slurm.gpus.to_string()),
        ("cpus", slurm.cpus.to_string()),
        ("mem", slurm.mem.clone()),
        ("sbatch_extra", extra.join("\n")),
        ("env_exports", exports.join("\n")),
    ]);

    let mut out = String::with_capacity(template.len() + 256);
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after
            .find("}}")
            .context("the sbatch template has a `{{` without a closing `}}`")?;
        let key = after[..end].trim();
        let value = values.get(key).with_context(|| {
            format!(
                "unknown placeholder {{{{{key}}}}} in the sbatch template. Known: {}",
                values.keys().copied().collect::<Vec<_>>().join(", ")
            )
        })?;
        out.push_str(value);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join(DEFAULTS_FILE),
            r#"
            template = "slurm/job.sbatch"
            [slurm]
            partition = "robocup"
            cpus = 4
            requeue = true
            [env]
            SHARED = "1"
            [files]
            exclude = [".venv"]
            "#,
        );
        write(&dir.path().join("slurm/job.sbatch"), "#!/bin/bash\n");
        write(
            &dir.path().join("tasks/yolo/task.toml"),
            r#"
            description = "a yolo task"
            command = "python train.py"
            [slurm]
            cpus = 8
            [env]
            SHARED = "2"
            OWN = "x"
            [files]
            exclude = ["*.pt"]
            include = ["dataset/", "./extra.txt"]
            results = ["out"]
            "#,
        );
        write(
            &dir.path().join("tasks/broken/task.toml"),
            "command = \"x\"\nunknown = 1\n",
        );
        fs::create_dir_all(dir.path().join("tasks/not-a-task")).unwrap();
        dir
    }

    #[test]
    fn discovers_tasks_and_reports_broken_ones() {
        let dir = repo();
        let tasks = discover(dir.path()).unwrap();
        assert_eq!(tasks.len(), 2);
        assert!(tasks[0].is_err(), "broken sorts first");
        assert_eq!(tasks[1].as_ref().unwrap().name, "yolo");
    }

    #[test]
    fn task_values_win_over_defaults() {
        let dir = repo();
        let task = load(dir.path(), "yolo").unwrap();
        assert_eq!(task.slurm.partition, "robocup");
        assert_eq!(task.slurm.cpus, 8);
        assert_eq!(task.slurm.gpus, 1);
        assert!(task.slurm.requeue);
        assert_eq!(task.env["SHARED"], "2");
        assert_eq!(task.exclude, vec![".venv", "*.pt"]);
        assert_eq!(
            task.include,
            vec!["tasks/yolo/dataset", "tasks/yolo/extra.txt"]
        );
        assert_eq!(task.results, vec!["tasks/yolo/out"]);
        assert_eq!(task.dir, "tasks/yolo");
        assert_eq!(task.template, dir.path().join("slurm/job.sbatch"));
    }

    #[test]
    fn include_must_stay_inside_the_task_folder() {
        for bad in ["", "/etc", "../other", "data/../../x", "a//b", "."] {
            assert!(
                check_task_path("include", bad).is_err(),
                "{bad:?} must be refused"
            );
        }
        assert_eq!(check_task_path("include", "./data/").unwrap(), "data");
    }

    #[test]
    fn unknown_task_lists_known_ones() {
        let dir = repo();
        let err = load(dir.path(), "nope").unwrap_err().to_string();
        assert!(err.contains("Known tasks: yolo"), "{err}");
        assert!(load(dir.path(), "../etc").is_err());
    }

    fn settings(task: &Task) -> RunSettings<'_> {
        RunSettings {
            task,
            run_id: "20261210-120000-abc12345",
            run_dir: "/lustre/me/runs/yolo/20261210-120000-abc12345",
            root: "/lustre/me",
            uv_cache_dir: "/lustre/me/uv_cache",
            git_sha: "abc12345",
            command: "python train.py --epochs 1",
            env: BTreeMap::from([("A".to_owned(), "it's".to_owned())]),
            slurm: task.slurm.clone(),
        }
    }

    #[test]
    fn renders_placeholders() {
        let dir = repo();
        let task = load(dir.path(), "yolo").unwrap();
        let out = render(
            "#SBATCH -p {{partition}}\n{{ sbatch_extra }}\ncd {{run_dir}}/{{task_dir}}\n{{env_exports}}\nuv run {{command}}\n",
            &settings(&task),
        )
        .unwrap();
        assert!(out.contains("#SBATCH -p robocup\n"));
        assert!(out.contains("#SBATCH --gres=gpu:1\n#SBATCH --requeue\n"));
        assert!(out.contains("cd /lustre/me/runs/yolo/20261210-120000-abc12345/tasks/yolo\n"));
        assert!(out.contains(r"export A='it'\''s'"));
        assert!(out.contains("uv run python train.py --epochs 1\n"));
    }

    #[test]
    fn rejects_unknown_placeholders() {
        let dir = repo();
        let task = load(dir.path(), "yolo").unwrap();
        let err = render("{{partiton}}", &settings(&task)).unwrap_err();
        assert!(err.to_string().contains("partiton"));
        assert!(render("{{oops", &settings(&task)).is_err());
    }

    #[test]
    fn checks_env_names() {
        assert!(check_env_name("MLFLOW_TRACKING_URI").is_ok());
        assert!(check_env_name("1X").is_err());
        assert!(check_env_name("A-B").is_err());
    }
}
