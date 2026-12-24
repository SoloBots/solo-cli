//! `solo ml`: run the training tasks of solo-ml on the HPC cluster.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};

use crate::config::{Config, HpcConfig};
use crate::interrupt;
use crate::ml::queue::{self, Forecast, Job, Partition};
use crate::ml::runs::{self, CleanRules, LOG_FILE, Listing, MARKER_FILE, Marker, Run, SCRIPT_FILE};
use crate::ml::task::{self, RunSettings};
use crate::ml::{is_safe_name, is_safe_remote_path, mlflow, promote, snapshot};
use crate::repos;
use crate::robot::ssh::{Auth, HostKeys, Session, quote};
use crate::ui;

const ML_REPO: &str = "solo-ml";
/// The team's Slurm partition.
const TEAM_PARTITION: &str = "robocup";
/// Waiting jobs that `solo ml status` lists at most.
const WAITING_SHOWN: usize = 15;
/// Upload size above which `solo ml run` warns that something big is not excluded.
const LARGE_UPLOAD: usize = 50 * 1024 * 1024;

#[derive(Subcommand, Debug, Clone)]
pub enum MlCommand {
    /// Save the cluster login and folders in config.toml
    Setup(SetupArgs),
    /// Log in to the cluster and check that Slurm, uv and the run folder work
    Check,
    /// List the tasks in your solo-ml checkout
    List,
    /// Upload a snapshot of solo-ml and submit a task as a Slurm job
    Run(RunArgs),
    /// Show runs and their jobs, and if the robocup partition is free (or when it will be)
    Status(StatusArgs),
    /// Print the log of a run
    Logs(LogsArgs),
    /// Cancel the Slurm job of a run
    Cancel(TargetArgs),
    /// Download the files of a run
    Pull(PullArgs),
    /// Delete old finished runs from the cluster (never active jobs)
    Clean(CleanArgs),
    /// Copy a run's policy.onnx from MLflow into solo-core, for the simulator and the robot
    Promote(PromoteArgs),
}

#[derive(Args, Debug, Clone, Default)]
pub struct SetupArgs {
    /// SSH login node
    #[arg(long)]
    pub host: Option<String>,
    /// User name on the cluster
    #[arg(long)]
    pub user: Option<String>,
    /// Folder on the cluster for runs, caches and datasets (on lustre)
    #[arg(long)]
    pub root: Option<String>,
    /// uv package cache on the cluster
    #[arg(long)]
    pub uv_cache_dir: Option<String>,
    /// Private key for the cluster (default: SSH agent, then ~/.ssh/id_*)
    #[arg(long, value_name = "FILE")]
    pub identity: Option<PathBuf>,
    /// MLflow tracking server, exported to every job as MLFLOW_TRACKING_URI
    #[arg(long, value_name = "URL")]
    pub mlflow_uri: Option<String>,
}

#[derive(Args, Debug, Clone)]
#[command(after_help = "\
Everything after `--` is appended to the task's command, e.g.
  solo ml run yolo-ball-dummy -- --epochs 10

The run gets its own folder <root>/runs/<task>/<date>-<commit>/ on the cluster with a
copy of your solo-ml checkout (including uncommitted changes, minus .gitignore'd files),
the rendered job.sbatch and the job's train.log.

With --local the task runs here instead, in your checkout's task folder with
`uv run <command>`, and writes its outputs there (nothing is uploaded), e.g.
  solo ml run --local dinov3-embed")]
pub struct RunArgs {
    /// Task name (see `solo ml list`)
    pub task: String,
    /// Extra arguments for the task's command
    #[arg(last = true)]
    pub args: Vec<String>,
    /// Run the task on this machine in the task folder instead of on the cluster
    #[arg(long, conflicts_with_all = ["time", "partition", "gpus", "sync", "follow"])]
    pub local: bool,
    /// Show the job script and the files that would be uploaded, without connecting
    /// (with --local: the command that would run)
    #[arg(long)]
    pub dry_run: bool,
    /// Override the time limit, e.g. 04:00:00
    #[arg(long)]
    pub time: Option<String>,
    /// Override the partition
    #[arg(long)]
    pub partition: Option<String>,
    /// Override the number of GPUs
    #[arg(long)]
    pub gpus: Option<u32>,
    /// Run `uv sync` on the login node before submitting (for compute nodes without internet)
    #[arg(long)]
    pub sync: bool,
    /// Follow the log after submitting (Ctrl+C stops following, not the job)
    #[arg(short, long)]
    pub follow: bool,
}

#[derive(Args, Debug, Clone)]
#[command(after_help = "\
Below the runs it shows the sinfo and squeue commands it runs on the cluster and what they
found. Free means that a job for one GPU could start now. The estimate uses the time limits
of running jobs and Slurm's planned start of waiting ones. Jobs often finish before their
limit, so it can be free earlier.")]
pub struct StatusArgs {
    /// Only show runs of this task
    pub task: Option<String>,
    /// Show every run instead of the newest 15
    #[arg(short, long)]
    pub all: bool,
    /// Slurm partition to check
    #[arg(long, default_value = TEAM_PARTITION)]
    pub partition: String,
}

#[derive(Args, Debug, Clone)]
#[command(after_help = "\
A run is either <task>/<run id> (a unique prefix of the run id is enough), a task name
for its newest run, or a Slurm job id. Without it the newest run is used.")]
pub struct TargetArgs {
    /// Run, task or job id (default: the newest run)
    pub run: Option<String>,
}

#[derive(Args, Debug, Clone)]
pub struct LogsArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// Keep printing new lines (Ctrl+C stops following, not the job)
    #[arg(short, long)]
    pub follow: bool,
    /// Number of lines to show
    #[arg(short = 'n', long, default_value_t = 100)]
    pub lines: u32,
}

#[derive(Args, Debug, Clone)]
pub struct PullArgs {
    #[command(flatten)]
    pub target: TargetArgs,
    /// Only download these paths, relative to the run folder (repeatable)
    #[arg(short, long = "path", value_name = "PATH")]
    pub paths: Vec<String>,
    /// Local folder (default: <solo-ml>/pulled/<task>/<run id>)
    #[arg(long, value_name = "DIR")]
    pub to: Option<PathBuf>,
    /// Download the whole run folder even if the task lists `[files] results`
    #[arg(long, conflicts_with = "paths")]
    pub all: bool,
}

#[derive(Args, Debug, Clone)]
#[command(after_help = "\
RUN is one of
  <MLflow run id>    the 32 characters shown in MLflow, also in the run's URL
  <task>/<run id>    solo's run id, the run's name in MLflow (a unique start is enough)
  <run id>           the same without the task
  <task>             the newest cluster run of a task
  <job id>           a Slurm job id

The policy is downloaded from MLflow, not from the cluster, so the run folder can be gone.
Access comes from [local.env] in config.toml or your shell (the shell wins):
  MLFLOW_TRACKING_URI         the server, required
  MLFLOW_TRACKING_USERNAME, MLFLOW_TRACKING_PASSWORD
                              if the server needs a login
  MLFLOW_TRACKING_TOKEN       or a token instead

It goes to <solo-core>/models/<name>/policy.onnx with a provenance.toml that records the
run, its job, the solo-ml commit and the file's sha256. Commit both in solo-core: the
simulator and the robot run that file, never one fetched from MLflow.")]
pub struct PromoteArgs {
    /// The run in MLflow: its id, <task>/<run id>, a task name or a Slurm job id
    #[arg(required_unless_present = "file")]
    pub run: Option<String>,
    /// Promote this local policy.onnx instead of one from a run in MLflow
    #[arg(long, value_name = "FILE", conflicts_with = "run")]
    pub file: Option<PathBuf>,
    /// Folder under solo-core/models/ (default: the run's task)
    #[arg(long)]
    pub name: Option<String>,
    /// With --file: the run the file comes from, kept in provenance.toml
    #[arg(long, requires = "file")]
    pub run_id: Option<String>,
}

#[derive(Args, Debug, Clone)]
#[command(after_help = "\
A run is removed only if its job is no longer pending or running in Slurm, it started
longer ago than --older-than, and it is not one of the --keep newest runs of its task.
Runs whose upload or submission failed count as finished.")]
pub struct CleanArgs {
    /// Only clean runs of this task
    pub task: Option<String>,
    /// Only remove runs that started at least this long ago (e.g. 12h, 7d, 2w)
    #[arg(long, default_value = "7d")]
    pub older_than: String,
    /// Always keep this many of the newest runs of each task
    #[arg(long, default_value_t = 1)]
    pub keep: usize,
    /// Only delete the runs' Python environments (.venv), keep logs and outputs
    #[arg(long)]
    pub venv_only: bool,
    /// Show what would be removed without deleting anything
    #[arg(long)]
    pub dry_run: bool,
    /// Don't ask for confirmation
    #[arg(short, long)]
    pub yes: bool,
}

pub fn run(command: MlCommand) -> Result<()> {
    match command {
        MlCommand::Setup(args) => setup(args),
        MlCommand::List => list(),
        MlCommand::Run(args) if args.local => run_local(&args),
        MlCommand::Run(args) => submit(&args),
        MlCommand::Check => with_cluster(async |c| check(c).await),
        MlCommand::Status(args) => {
            if !is_safe_name(&args.partition) {
                bail!("`{}` is not a partition name", args.partition);
            }
            with_cluster(async |c| {
                runs_status(c, &args).await?;
                // The partition's commands start with an empty line of their own.
                queue(c, &args.partition).await
            })
        }
        // `logs` handles Ctrl+C itself, so following can end with its own message.
        MlCommand::Logs(args) => connect_and(async |c| logs(c, &args).await),
        MlCommand::Cancel(args) => with_cluster(async |c| cancel(c, &args).await),
        MlCommand::Pull(args) => with_cluster(async |c| pull(c, &args).await),
        MlCommand::Clean(args) => with_cluster(async |c| clean(c, &args).await),
        MlCommand::Promote(args) if args.file.is_some() => promote_file(&args),
        MlCommand::Promote(args) => promote_run(&args),
    }
}

// ---------------------------------------------------------------------------------------
// Local commands

fn ml_repo(config: &Config) -> Result<&Path> {
    config.require_repo(ML_REPO)
}

fn list() -> Result<()> {
    let config = Config::load()?;
    let repo = ml_repo(&config)?;
    let tasks = task::discover(repo)?;
    if tasks.is_empty() {
        println!("No tasks in {}/{}/", repo.display(), task::TASKS_DIR);
        return Ok(());
    }
    let width = tasks
        .iter()
        .flatten()
        .map(|t| t.name.len())
        .max()
        .unwrap_or(0);
    for task in tasks {
        match task {
            Ok(task) => {
                let s = &task.slurm;
                println!(
                    "  {:width$}  {}  [{} · {} · {} GPU · {} CPU · {}]",
                    task.name, task.description, s.partition, s.time, s.gpus, s.cpus, s.mem
                );
            }
            Err(err) => println!("  ⚠️  {err:#}"),
        }
    }
    Ok(())
}

fn setup(args: SetupArgs) -> Result<()> {
    let original = Config::load()?;
    let mut config = original.clone();
    let old = original.hpc.clone();
    let interactive = ui::is_interactive();

    let ask = |prompt: &str, given: Option<String>, default: Option<String>| -> Result<String> {
        if let Some(value) = given {
            return Ok(value);
        }
        if interactive {
            let prompt = match &default {
                Some(d) => format!("{prompt} [{d}]"),
                None => prompt.to_owned(),
            };
            if let Some(answer) = ui::input(&prompt) {
                return Ok(answer);
            }
        }
        default.with_context(|| format!("{prompt}: no value given"))
    };

    let host = ask(
        "Cluster login node",
        args.host,
        Some(old.as_ref().map_or_else(
            || "slurm-login.hpc-service.hu-berlin.de".to_owned(),
            |h| h.host.clone(),
        )),
    )?;
    let user = ask(
        "Cluster user",
        args.user,
        old.as_ref().map(|h| h.user.clone()),
    )?;
    let root = ask(
        "Folder for solo ml on the cluster",
        args.root,
        Some(old.as_ref().map_or_else(
            || format!("/lustre/informatik/{user}/solo-ml"),
            |h| h.root.clone(),
        )),
    )?;
    let root = root.trim_end_matches('/').to_owned();
    let default_cache = old
        .as_ref()
        // Keep whatever cache is in use now, including the implicit `<root>/uv_cache`.
        .map(HpcConfig::uv_cache_dir)
        .unwrap_or_else(|| match root.rsplit_once('/') {
            Some((parent, _)) if !parent.is_empty() => format!("{parent}/uv_cache"),
            _ => format!("{root}/uv_cache"),
        });
    let uv_cache_dir = ask(
        "uv cache on the cluster",
        args.uv_cache_dir,
        Some(default_cache),
    )?;
    for path in [&root, &uv_cache_dir] {
        if !is_safe_remote_path(path) {
            bail!("`{path}` must be an absolute path of letters, digits, `/`, `-`, `_` and `.`");
        }
    }

    let mut env = old.as_ref().map(|h| h.env.clone()).unwrap_or_default();
    let old_uri = env.get("MLFLOW_TRACKING_URI").cloned();
    let uri = match args.mlflow_uri {
        Some(uri) => Some(uri),
        None if interactive => {
            let prompt = match &old_uri {
                Some(uri) => format!("MLflow tracking URI [{uri}]"),
                None => "MLflow tracking URI (empty to skip)".to_owned(),
            };
            ui::input(&prompt).or(old_uri)
        }
        None => old_uri,
    };
    match uri {
        Some(uri) if !uri.is_empty() => {
            env.insert("MLFLOW_TRACKING_URI".to_owned(), uri);
        }
        _ => {
            env.remove("MLFLOW_TRACKING_URI");
        }
    }

    config.hpc = Some(HpcConfig {
        host,
        user,
        port: old.as_ref().map_or(22, |h| h.port),
        identity: args
            .identity
            .or_else(|| old.as_ref().and_then(|h| h.identity.clone())),
        root,
        uv_cache_dir: Some(uv_cache_dir),
        sync_on_login: old.as_ref().is_some_and(|h| h.sync_on_login),
        env,
    });
    let path = config.save_changes(&original)?;
    println!("✅ Saved the cluster settings to {}", path.display());
    println!(
        "   Put MLflow credentials (MLFLOW_TRACKING_USERNAME=..., MLFLOW_TRACKING_PASSWORD=...)\n   \
         in ~/.config/solo-ml/env on the cluster, never in config.toml or the repository.\n   \
         Run `solo ml check` to test the connection."
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Connecting

/// Login data and an open session to the cluster.
struct Cluster {
    hpc: HpcConfig,
    session: Session,
}

impl Cluster {
    fn root(&self) -> &str {
        self.hpc.root.trim_end_matches('/')
    }

    async fn sh(&self, script: &str) -> Result<crate::robot::ssh::Output> {
        self.session
            .exec(&format!("bash -c {}", quote(script)), None)
            .await
    }

    async fn listing(&self) -> Result<Listing> {
        let output = self
            .sh(&runs::listing_script(self.root()))
            .await?
            .check("listing runs")?;
        runs::parse_listing(&output.stdout)
    }

    /// Runs `script` and shows its output as it arrives.
    async fn stream(&self, script: &str, stdin: Option<&[u8]>) -> Result<u32> {
        self.session
            .exec_streaming(
                &format!("bash -c {}", quote(script)),
                stdin,
                &mut io::stdout(),
                &mut io::stderr(),
            )
            .await
    }
}

fn hpc_config(config: &Config) -> Result<HpcConfig> {
    let hpc = config.require_hpc()?.clone();
    if !is_safe_remote_path(hpc.root.trim_end_matches('/')) {
        bail!(
            "[hpc] root = {:?} must be an absolute path of letters, digits, `/`, `-`, `_` and `.`",
            hpc.root
        );
    }
    if !is_safe_remote_path(&hpc.uv_cache_dir()) {
        bail!(
            "[hpc] uv_cache_dir = {:?} is not a safe absolute path",
            hpc.uv_cache_dir()
        );
    }
    Ok(hpc)
}

/// The ways of logging in to try, in order.
fn auth_methods(hpc: &HpcConfig) -> Result<Vec<Auth>> {
    if let Some(identity) = &hpc.identity {
        let path = repos::expand_tilde(identity)?;
        return Ok(vec![key_auth(path)?]);
    }
    let mut methods = vec![Auth::Agent];
    if let Some(home) = dirs::home_dir() {
        for name in ["id_ed25519", "id_ecdsa", "id_rsa"] {
            let path = home.join(".ssh").join(name);
            if path.is_file() {
                // A default key that cannot be unlocked is skipped, the agent may have it.
                if let Ok(auth) = key_auth(path) {
                    methods.push(auth);
                }
            }
        }
    }
    Ok(methods)
}

/// Loads a key, asking for its passphrase if it is encrypted.
fn key_auth(path: PathBuf) -> Result<Auth> {
    match russh::keys::load_secret_key(&path, None) {
        Ok(_) => Ok(Auth::Key {
            path,
            passphrase: None,
        }),
        Err(russh::keys::Error::KeyIsEncrypted) => {
            if !ui::is_interactive() {
                bail!("{} is encrypted, load it into ssh-agent", path.display());
            }
            let passphrase = ui::password(&format!("Passphrase for {}", path.display()))
                .context("no passphrase given")?;
            // Check it now, so a wrong passphrase skips this key instead of ending the login.
            russh::keys::load_secret_key(&path, Some(&passphrase))
                .with_context(|| format!("wrong passphrase for {}", path.display()))?;
            Ok(Auth::Key {
                path,
                passphrase: Some(passphrase),
            })
        }
        Err(err) => Err(err).with_context(|| format!("could not load SSH key {}", path.display())),
    }
}

async fn connect(hpc: HpcConfig) -> Result<Cluster> {
    let methods = auth_methods(&hpc)?;
    eprintln!("🔌 Connecting to {}@{}", hpc.user, hpc.host);
    let session = Session::connect_with(&hpc.host, hpc.port, &hpc.user, &methods, HostKeys::KnownHosts)
        .await
        .with_context(|| {
            format!(
                "could not log in to {}. solo uses your SSH agent, ~/.ssh/id_ed25519 / id_ecdsa / id_rsa, \
                 or `identity` in [hpc]; jump hosts from ~/.ssh/config are not supported",
                hpc.host
            )
        })?;
    Ok(Cluster { hpc, session })
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("failed to start the async runtime")
}

/// Connects, runs `action` and disconnects. Ctrl+C in the interactive session
/// stops `action`.
fn with_cluster<F>(action: F) -> Result<()>
where
    F: AsyncFnOnce(&Cluster) -> Result<()>,
{
    connect_and(async |cluster| interrupt::cancellable(action(cluster)).await)
}

/// Like [`with_cluster`], but leaves Ctrl+C handling to `action`.
fn connect_and<F>(action: F) -> Result<()>
where
    F: AsyncFnOnce(&Cluster) -> Result<()>,
{
    let config = Config::load()?;
    let hpc = hpc_config(&config)?;
    runtime()?.block_on(async move {
        let cluster = interrupt::cancellable(connect(hpc)).await?;
        let result = action(&cluster).await;
        let _ = cluster.session.close().await;
        result
    })
}

// ---------------------------------------------------------------------------------------
// Cluster commands

async fn check(cluster: &Cluster) -> Result<()> {
    let root = quote(cluster.root());
    let cache = quote(&cluster.hpc.uv_cache_dir());
    let script = format!(
        r#"export PATH="$HOME/.local/bin:$PATH"
failed=0
echo "host     $(hostname)"
printf 'sbatch   '; command -v sbatch || {{ echo "missing"; failed=1; }}
printf 'squeue   '; command -v squeue || {{ echo "missing"; failed=1; }}
printf 'uv       '
if command -v uv >/dev/null; then echo "$(command -v uv) $(uv --version)"
else echo 'missing (install: curl -LsSf https://astral.sh/uv/install.sh | sh)'; failed=1; fi
if mkdir -p {root}/runs {cache} && touch {root}/.solo-write-test && rm {root}/.solo-write-test
then echo "root     {root_shown} is writable"
else echo "root     {root_shown} is NOT writable"; failed=1; fi
[ -f "$HOME/.config/solo-ml/env" ] && echo "secrets  ~/.config/solo-ml/env found" || echo "secrets  no ~/.config/solo-ml/env (only needed if MLflow wants a login)"
if jobs=$(squeue -h -u "$USER" 2>&1); then echo "jobs     $(printf '%s' "$jobs" | grep -c .)"
else echo "jobs     squeue failed: $jobs"; failed=1; fi
exit $failed
"#,
        root_shown = cluster.root()
    );
    let status = cluster.stream(&script, None).await?;
    match cluster.hpc.env.get("MLFLOW_TRACKING_URI") {
        Some(uri) => println!("mlflow   {uri}"),
        None => println!(
            "mlflow   no MLFLOW_TRACKING_URI in [hpc.env], runs log to mlruns/ in the run folder"
        ),
    }
    if status != 0 {
        bail!("some checks failed, see above");
    }
    Ok(())
}

/// The task's command with the extra arguments from the command line, shell quoted.
fn full_command(task: &task::Task, args: &[String]) -> Result<String> {
    let mut command = task.command.clone();
    for arg in args {
        command.push(' ');
        command.push_str(&shlex::try_quote(arg).context("arguments cannot contain NUL bytes")?);
    }
    Ok(command)
}

/// Program arguments of a local run: the task's command split like a POSIX shell would,
/// then the extra arguments as they are. `uv` gets them directly, so no shell is needed
/// (Windows has none by default).
fn local_argv(task: &task::Task, args: &[String]) -> Result<Vec<String>> {
    let mut argv = shlex::split(&task.command).with_context(|| {
        format!(
            "could not split the command of {} into arguments: {}",
            task.name, task.command
        )
    })?;
    argv.extend(args.iter().cloned());
    Ok(argv)
}

/// Environment of a local run: what the job script would set that makes sense here.
fn local_env(task: &task::Task, git_sha: &str) -> BTreeMap<String, String> {
    let mut env = BTreeMap::from([
        ("SOLO_TASK".to_owned(), task.name.clone()),
        ("SOLO_RUN_ID".to_owned(), "local".to_owned()),
        ("SOLO_GIT_SHA".to_owned(), git_sha.to_owned()),
    ]);
    env.extend(task.env.clone());
    env
}

/// `solo ml run --local`: runs the task's command with `uv run` in the local task folder.
fn run_local(args: &RunArgs) -> Result<()> {
    let config = Config::load()?;
    let repo = ml_repo(&config)?.to_path_buf();
    let task = task::load(&repo, &args.task)?;
    let argv = local_argv(&task, &args.args)?;
    let command = format!("uv run {}", full_command(&task, &args.args)?);
    let dir = repo.join(&task.dir);
    // Weakest first: [local.env], then what the job script would set.
    let additional = config.local.additional_env();
    for key in additional.keys() {
        task::check_env_name(key).context("in [local.env] of config.toml")?;
    }
    let env = local_env(&task, &snapshot::git_sha(&repo)?);
    for key in env.keys() {
        task::check_env_name(key).with_context(|| format!("in [env] of {}", task.dir))?;
    }

    println!("▶️  {} in {}", command, dir.display());
    if args.dry_run {
        for (key, value) in &env {
            println!("   {key}={value}");
        }
        // These may be secrets.
        for key in additional.keys().filter(|key| !env.contains_key(*key)) {
            println!("   {key}=<from [local.env]>");
        }
        return Ok(());
    }
    let status = std::process::Command::new("uv")
        .arg("run")
        .args(&argv)
        .current_dir(&dir)
        .envs(&additional)
        .envs(&env)
        .status()
        .with_context(|| {
            format!(
                "could not start uv in {} (is it installed? https://docs.astral.sh/uv/)",
                dir.display()
            )
        })?;
    if !status.success() {
        bail!("{} stopped: {status}", task.name);
    }
    println!(
        "\n✅ {} finished, its outputs are in {}",
        task.name,
        dir.display()
    );
    Ok(())
}

fn submit(args: &RunArgs) -> Result<()> {
    let config = Config::load()?;
    let repo = ml_repo(&config)?.to_path_buf();
    let mut task = task::load(&repo, &args.task)?;
    if let Some(time) = &args.time {
        task.slurm.time = time.clone();
    }
    if let Some(partition) = &args.partition {
        task.slurm.partition = partition.clone();
    }
    if let Some(gpus) = args.gpus {
        task.slurm.gpus = gpus;
    }

    let snapshot = snapshot::create(&repo, &task.exclude, &task.include)?;
    let size = snapshot.archive.len();
    let started = runs::now();
    let run_id = format!("{}-{}", runs::stamp(started), snapshot.git_sha);

    let hpc = if args.dry_run {
        config.hpc.clone().unwrap_or_else(|| HpcConfig {
            host: "<host>".into(),
            user: "<user>".into(),
            port: 22,
            identity: None,
            root: "/lustre/<you>/solo-ml".into(),
            uv_cache_dir: None,
            sync_on_login: false,
            env: BTreeMap::new(),
        })
    } else {
        hpc_config(&config)?
    };
    let root = hpc.root.trim_end_matches('/').to_owned();
    let run_dir = runs::run_dir(&root, &task.name, &run_id);
    let uv_cache_dir = hpc.uv_cache_dir();

    let command = full_command(&task, &args.args)?;
    let mut env = hpc.env.clone();
    for key in env.keys() {
        task::check_env_name(key).context("in [hpc.env] of config.toml")?;
    }
    env.extend(task.env.clone());

    let template = fs::read_to_string(&task.template)
        .with_context(|| format!("could not read {}", task.template.display()))?;
    let script = task::render(
        &template,
        &RunSettings {
            task: &task,
            run_id: &run_id,
            run_dir: &run_dir,
            root: &root,
            uv_cache_dir: &uv_cache_dir,
            git_sha: &snapshot.git_sha,
            command: &command,
            env,
            slurm: task.slurm.clone(),
        },
    )?;

    println!(
        "📦 {} file(s), {} compressed, commit {}",
        snapshot.files.len(),
        human_size(size as u64),
        snapshot.git_sha
    );
    if size > LARGE_UPLOAD {
        println!("⚠️  That is a lot. Add big files to .gitignore or [files] exclude in task.toml.");
    }

    if args.dry_run {
        println!("\nFiles:");
        for file in &snapshot.files {
            println!("  {file}");
        }
        println!("\nRun folder: {run_dir}\n\n{SCRIPT_FILE}:\n{script}");
        return Ok(());
    }

    let marker = Marker {
        task: task.name.clone(),
        run_id: run_id.clone(),
        job_id: String::new(),
        submitted: started,
        git_sha: snapshot.git_sha.clone(),
        command: command.clone(),
        exit_code: None,
    };
    let sync = args.sync || hpc.sync_on_login;
    let follow = args.follow;
    let task_dir = task.dir.clone();

    runtime()?.block_on(async move {
        let cluster = interrupt::cancellable(connect(hpc)).await?;
        let result = interrupt::cancellable(upload_and_submit(
            &cluster,
            &run_dir,
            &task_dir,
            &snapshot.archive,
            &script,
            marker,
            sync,
        ))
        .await;
        let result = match result {
            Ok(job_id) => {
                println!(
                    "\n✅ Submitted {}/{run_id} as Slurm job {job_id}",
                    task.name
                );
                println!("   Log:    solo ml logs {}/{run_id} -f", task.name);
                println!("   Status: solo ml status {}", task.name);
                if follow {
                    follow_log(&cluster, &run_dir, 50).await.with_context(|| {
                        format!("job {job_id} was submitted, but following its log failed")
                    })
                } else {
                    Ok(())
                }
            }
            Err(err) => Err(err),
        };
        let _ = cluster.session.close().await;
        result
    })
}

async fn upload_and_submit(
    cluster: &Cluster,
    run_dir: &str,
    task_dir: &str,
    archive: &[u8],
    script: &str,
    mut marker: Marker,
    sync: bool,
) -> Result<String> {
    let dir = quote(run_dir);
    let parent = quote(run_dir.rsplit_once('/').map_or(run_dir, |(p, _)| p));

    println!("⬆️  Uploading to {run_dir}");
    cluster
        .session
        .exec(
            &format!("mkdir -p {parent} && mkdir {dir} && tar -xzf - -C {dir}"),
            Some(archive),
        )
        .await?
        .check("uploading the snapshot")?;
    cluster
        .session
        .write_file(&format!("{run_dir}/{SCRIPT_FILE}"), script.as_bytes())
        .await?;

    if sync {
        println!("🐍 Installing the Python environment on the login node (uv sync)");
        let script = format!(
            r#"set -e
export PATH="$HOME/.local/bin:$PATH"
export UV_CACHE_DIR={cache}
export UV_PYTHON_INSTALL_DIR={root}/uv_python
export UV_PROJECT_ENVIRONMENT={dir}/.venv
export UV_LINK_MODE=hardlink
cd {dir}/{task_dir}
uv sync --frozen
"#,
            cache = quote(&cluster.hpc.uv_cache_dir()),
            root = quote(cluster.root()),
            task_dir = quote(task_dir),
        );
        let status = cluster.stream(&script, None).await?;
        if status != 0 {
            bail!("uv sync failed on the login node (exit status {status}), nothing was submitted");
        }
    }

    let output = cluster
        // `--chdir` on the command line wins over the script, so the job always runs inside
        // the run folder and `clean` can tie it to that folder even without a marker.
        .sh(&format!(
            "cd {dir} && sbatch --parsable --chdir={workdir} {SCRIPT_FILE}",
            workdir = quote(&format!("{run_dir}/{task_dir}"))
        ))
        .await?
        .check("sbatch")?;
    // `--parsable` prints `<job id>` or `<job id>;<cluster>`.
    let job_id = output
        .stdout
        .trim()
        .split(';')
        .next()
        .filter(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()))
        .with_context(|| format!("unexpected sbatch output: {}", output.stdout.trim()))?
        .to_owned();

    marker.job_id = job_id.clone();
    let text = toml::to_string(&marker).context("failed to write the run marker")?;
    if let Err(err) = cluster
        .session
        .write_file(&format!("{run_dir}/{MARKER_FILE}"), text.as_bytes())
        .await
    {
        eprintln!(
            "⚠️  Job {job_id} is running, but the run marker could not be written: {err:#}\n   \
             `solo ml status` will show the run without a job id."
        );
    }
    Ok(job_id)
}

async fn follow_log(cluster: &Cluster, run_dir: &str, lines: u32) -> Result<()> {
    println!("📜 Following {LOG_FILE} (Ctrl+C stops following, the job keeps running)\n");
    let command = format!(
        "tail -n {lines} -F {}",
        quote(&format!("{run_dir}/{LOG_FILE}"))
    );
    let tail = cluster.stream(&command, None);
    // Ctrl+C in the interactive session ends up here; on the command line it
    // ends the process, which also stops following.
    let status = tokio::select! {
        status = tail => status?,
        () = interrupt::wait() => {
            println!("\n⏹️  Stopped following, the job keeps running");
            return Ok(());
        }
    };
    if status != 0 {
        bail!("could not read {run_dir}/{LOG_FILE} (tail exit status {status})");
    }
    Ok(())
}

/// The runs part of `solo ml status`.
async fn runs_status(cluster: &Cluster, args: &StatusArgs) -> Result<()> {
    let listing = cluster.listing().await?;
    let mut shown: Vec<&Run> = listing
        .runs
        .iter()
        .filter(|run| args.task.as_deref().is_none_or(|task| task == run.task))
        .collect();
    if shown.is_empty() {
        match &args.task {
            Some(task) => println!("No runs of {task} yet."),
            None => println!("No runs yet. Start one with `solo ml run <task>`."),
        }
        return Ok(());
    }
    let hidden = if args.all {
        0
    } else {
        shown.len().saturating_sub(15)
    };
    shown.drain(..hidden);

    // Ask sacct how finished jobs ended. Not every cluster keeps accounting, so failure is fine.
    let finished: Vec<&str> = shown
        .iter()
        .filter(|run| !listing.is_active(run))
        .filter_map(|run| run.job_id())
        .collect();
    let mut ended: BTreeMap<String, String> = BTreeMap::new();
    if !finished.is_empty() {
        let ids = finished.join(",");
        if let Ok(output) = cluster
            .sh(&format!(
                "sacct -n -X -P -o JobID,State,Elapsed -j {}",
                quote(&ids)
            ))
            .await
        {
            for line in output.stdout.lines() {
                let mut parts = line.split('|');
                if let (Some(id), Some(state), elapsed) = (parts.next(), parts.next(), parts.next())
                {
                    let state = state.split_whitespace().next().unwrap_or(state);
                    let text = match elapsed {
                        Some(e) if !e.is_empty() => format!("{state} after {e}"),
                        _ => state.to_owned(),
                    };
                    ended.insert(id.to_owned(), text);
                }
            }
        }
    }

    let now = runs::now();
    let width = shown.iter().map(|r| r.name().len()).max().unwrap_or(0);
    for run in &shown {
        let job = run.job_id().unwrap_or("-");
        let state = match (run.job_id(), &run.marker) {
            (None, _) if listing.is_active(run) => "🏃 active (job id unknown)".to_owned(),
            (None, _) => "⚠️  not submitted".to_owned(),
            (Some(id), _) if listing.active.contains_key(id) => {
                let state = &listing.active[id];
                let icon = if state == "RUNNING" { "🏃" } else { "⏳" };
                format!("{icon} {state}")
            }
            (Some(id), marker) => {
                match (ended.get(id), marker.as_ref().and_then(|m| m.exit_code)) {
                    (Some(state), _) if state.starts_with("COMPLETED") => format!("✅ {state}"),
                    (Some(state), _) => format!("❌ {state}"),
                    (None, Some(0)) => "✅ finished".to_owned(),
                    (None, Some(code)) => format!("❌ failed (exit {code})"),
                    (None, None) => "❔ ended".to_owned(),
                }
            }
        };
        let when = run
            .started()
            .map_or_else(String::new, |t| runs::age(now, t));
        println!("  {:width$}  {job:>8}  {when:>8}  {state}", run.name());
    }
    if hidden > 0 {
        println!("  … {hidden} older run(s), show them with --all");
    }
    Ok(())
}

/// Shows `command`, runs it on the cluster and returns its output.
async fn shown(cluster: &Cluster, command: &str) -> Result<String> {
    println!("\n$ {command}");
    // The program, after any `NAME=value` in front of it.
    let what = command.split(' ').find(|word| !word.contains('='));
    let what = what.unwrap_or(command);
    Ok(cluster.sh(command).await?.check(what)?.stdout)
}

async fn queue(cluster: &Cluster, partition: &str) -> Result<()> {
    // The clock only turns end times into "in 2h", so this command isn't shown.
    let date = cluster.sh(queue::DATE_COMMAND).await?.check("date")?.stdout;

    // What each command found goes right below it.
    let sinfo = shown(cluster, &queue::sinfo_command(partition)).await?;
    if sinfo.trim().is_empty() {
        bail!("the cluster has no partition `{partition}` (or you may not use it)");
    }
    print!(
        "{}",
        node_rows(&Partition::parse(partition, &date, &sinfo, "")?)
    );

    let mut squeue = shown(cluster, &queue::squeue_command(partition)).await?;
    let mut state = Partition::parse(partition, &date, &sinfo, &squeue)?;
    print!("{}", job_rows(&state));

    // Jobs from outside the partition only matter if they are what it has to wait for.
    let nodes = state.shared_nodes();
    if state.free() == 0 && !nodes.is_empty() && nodes.iter().all(|node| is_safe_name(node)) {
        squeue += &shown(cluster, &queue::squeue_nodes_command(&nodes)).await?;
        state = Partition::parse(partition, &date, &sinfo, &squeue)?;
        print!("{}", foreign_rows(&state));
    }
    print!("\n{}", queue_verdict(&state));
    Ok(())
}

/// Joins lines, each ended by a newline.
fn text(lines: Vec<String>) -> String {
    lines.iter().map(|line| format!("{line}\n")).collect()
}

fn node_rows(state: &Partition) -> String {
    let unit = state.unit;
    let rows = state.nodes.iter().map(|node| {
        format!(
            "  node {} ({}): {} of {} {}s in use",
            node.name,
            node.state,
            node.used(unit),
            node.total(unit),
            unit.name()
        )
    });
    text(rows.collect())
}

fn job_row(state: &Partition, job: &Job) -> String {
    let unit = state.unit;
    let time = |t: i64| queue::show_time(state.now, t);
    let when = match (job.pending(), job.start, job.end) {
        (true, Some(start), _) => format!("waiting, planned to start {}", time(start)),
        (true, None, _) => format!("waiting, no planned start ({})", job.reason),
        (false, _, Some(end)) => format!("running until {} at the latest", time(end)),
        (false, _, None) => "running, no time limit".to_owned(),
    };
    format!(
        "  job {}  {}  {} {}  {when}",
        job.id,
        job.user,
        job.amount(unit),
        unit.name()
    )
}

/// The partition's own jobs.
fn job_rows(state: &Partition) -> String {
    let mut lines: Vec<String> = state.running().map(|job| job_row(state, job)).collect();
    lines.extend(
        state
            .waiting()
            .take(WAITING_SHOWN)
            .map(|job| job_row(state, job)),
    );
    let waiting = state.waiting().count();
    if waiting > WAITING_SHOWN {
        lines.push(format!("  … {} more waiting", waiting - WAITING_SHOWN));
    }
    if lines.is_empty() {
        lines.push(format!("  no jobs in {}", state.name));
    }
    text(lines)
}

/// Jobs of other partitions on the same nodes.
fn foreign_rows(state: &Partition) -> String {
    let mut lines: Vec<String> = state
        .foreign()
        .map(|job| format!("{}  (partition {})", job_row(state, job), job.partition))
        .collect();
    if state.unexplained() > 0 {
        lines.push(format!(
            "  {} {}(s) used by jobs that Slurm does not show you",
            state.unexplained(),
            state.unit.name()
        ));
    }
    text(lines)
}

/// The answer below the commands.
fn queue_verdict(state: &Partition) -> String {
    let partition = &state.name;
    let unit = state.unit;
    let time = |t: i64| queue::show_time(state.now, t);
    let mut lines = Vec::new();

    let gap = |until: Option<i64>| {
        until.map(|t| {
            format!(
                "   Only until {}, then waiting jobs are planned to fill it.",
                time(t)
            )
        })
    };
    match state.forecast() {
        Forecast::Now { until } => {
            let (free, total) = (state.free(), state.total());
            lines.push(format!(
                "✅ {partition} is free: {free} of {total} {}s available now",
                unit.name()
            ));
            let own = state.running().any(|job| job.partition == *partition);
            if !own && state.unexplained() > 0 {
                lines.push(format!(
                    "   No {partition} job is running. The rest is used by jobs from outside \
                     {partition} on the same nodes."
                ));
            }
            lines.extend(gap(until));
        }
        Forecast::At { time: at, until } => {
            let when = if at <= state.now {
                "any moment now (a job is past its time limit)".to_owned()
            } else {
                format!(
                    "at {} (in {})",
                    time(at),
                    queue::show_duration(at - state.now)
                )
            };
            lines.push(format!(
                "⏳ {partition} is busy. Most likely a {} is free {when},\n   \
                 or earlier if jobs finish before their time limit.",
                unit.name()
            ));
            lines.extend(gap(until));
            if let Some(done) = state.all_done().filter(|done| *done > at) {
                lines.push(format!(
                    "   All {partition} jobs are done by about {}.",
                    time(done)
                ));
            }
        }
        Forecast::Unavailable => lines.push(format!(
            "❌ {partition} takes no jobs right now: none of its nodes is available"
        )),
        Forecast::Unknown => lines.push(format!(
            "⏳ {partition} is busy, and Slurm does not show when it has room again"
        )),
    }
    let unplanned = state.unplanned();
    if unplanned > 0 {
        lines.push(format!(
            "   ⚠️  {unplanned} waiting job(s) have no planned start yet and may go first."
        ));
    }
    text(lines)
}

async fn logs(cluster: &Cluster, args: &LogsArgs) -> Result<()> {
    let listing = interrupt::cancellable(cluster.listing()).await?;
    let run = listing.resolve(args.target.run.as_deref())?;
    let dir = run.dir(cluster.root());
    eprintln!("📜 {} (job {})", run.name(), run.job_id().unwrap_or("-"));
    if args.follow {
        follow_log(cluster, &dir, args.lines).await?;
        return Ok(());
    }
    let log = quote(&format!("{dir}/{LOG_FILE}"));
    let script = format!(
        "if [ -f {log} ]; then tail -n {} {log}; else echo 'No {LOG_FILE} yet, the job has probably not started.' >&2; fi",
        args.lines
    );
    let status = interrupt::cancellable(cluster.stream(&script, None)).await?;
    if status != 0 {
        bail!("could not read {dir}/{LOG_FILE} (tail exit status {status})");
    }
    Ok(())
}

async fn cancel(cluster: &Cluster, args: &TargetArgs) -> Result<()> {
    let listing = cluster.listing().await?;
    let run = listing.resolve(args.run.as_deref())?;
    let Some(job_id) = run.job_id() else {
        bail!(
            "{} was never submitted, there is no job to cancel",
            run.name()
        );
    };
    if !listing.is_active(run) {
        bail!("job {job_id} of {} is not active anymore", run.name());
    }
    cluster
        .sh(&format!("scancel {}", quote(job_id)))
        .await?
        .check("scancel")?;
    println!("🛑 Cancelled job {job_id} ({})", run.name());
    Ok(())
}

async fn pull(cluster: &Cluster, args: &PullArgs) -> Result<()> {
    let config = Config::load()?;
    let listing = cluster.listing().await?;
    let run = listing.resolve(args.target.run.as_deref())?;

    // A task with `[files] results` gets just those, back into its local task folder.
    let results = if args.paths.is_empty() && args.to.is_none() && !args.all {
        let repo = ml_repo(&config)?;
        match task::load(repo, &run.task) {
            Ok(task) => task.results,
            Err(err) => {
                println!("⚠️  {err:#}\n   Downloading the whole run instead.");
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    if !results.is_empty() {
        if listing.is_active(run) {
            println!(
                "⚠️  {} is still running, its results may be incomplete.",
                run.name()
            );
        }
        let repo = ml_repo(&config)?;
        println!(
            "⬇️  Downloading {} of {} into {}",
            results.join(", "),
            run.name(),
            repo.display()
        );
        let quoted: Vec<String> = results.iter().map(|path| quote(path)).collect();
        // Leave out results the job has not written (yet) instead of failing on them.
        let script = format!(
            "cd {} && set -- && for p in {}; do if [ -e \"$p\" ]; then set -- \"$@\" \"$p\"; fi; done && \
             if [ $# -eq 0 ]; then echo 'the run has no results yet' >&2; exit 3; fi && \
             tar -czf - -- \"$@\"",
            quote(&run.dir(cluster.root())),
            quoted.join(" ")
        );
        // Unpack next to the task first, then swap each result in whole, so files left
        // over from an earlier pull never mix with this run's results.
        let staging = tempfile::Builder::new()
            .prefix(".solo-pull-")
            .tempdir_in(repo)
            .context("could not create a temporary folder in the solo-ml checkout")?;
        let size = download(cluster, &script, staging.path()).await?;
        println!("✅ {} downloaded:", human_size(size));
        for path in &results {
            if replace_with(&staging.path().join(path), &repo.join(path))? {
                println!("   {}", repo.join(path).display());
            } else {
                println!("   {} (not in this run, left as it was)", path);
            }
        }
        return Ok(());
    }

    let dest = match &args.to {
        Some(dir) => dir.clone(),
        None => ml_repo(&config)?
            .join("pulled")
            .join(&run.task)
            .join(&run.run_id),
    };
    let paths = if args.paths.is_empty() {
        ".".to_owned()
    } else {
        let mut quoted = Vec::new();
        for path in &args.paths {
            let clean = path.trim_start_matches("./");
            if clean.starts_with('/') || clean.split('/').any(|p| p == "..") {
                bail!("`{path}` must be a path inside the run folder");
            }
            quoted.push(quote(clean));
        }
        quoted.join(" ")
    };

    println!("⬇️  Downloading {} to {}", run.name(), dest.display());
    let script = format!(
        "cd {} && tar -czf - --exclude=./.venv --exclude=.venv -- {paths}",
        quote(&run.dir(cluster.root()))
    );
    let size = download(cluster, &script, &dest).await?;
    println!("✅ {} downloaded to {}", human_size(size), dest.display());
    Ok(())
}

/// `<solo-core>/models/<name>/`, after checking the name.
fn model_dir(name: &str) -> Result<PathBuf> {
    promote::check_name(name)?;
    let config = Config::load()?;
    Ok(config
        .require_repo("solo-core")?
        .join(promote::MODELS_DIR)
        .join(name))
}

/// Refuses `path` if it is a symlink, so promoting never writes outside solo-core.
fn refuse_symlink(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            bail!(
                "{} is a symlink, solo ml promote only writes real files in solo-core",
                path.display()
            )
        }
        _ => Ok(()),
    }
}

/// Writes the policy and its provenance into `dir`, replacing an older promotion. Both
/// are staged first, so a failed write leaves the old pair as it was.
fn write_promoted(dir: &Path, policy: &[u8], provenance: &promote::Provenance) -> Result<()> {
    if let Some(models) = dir.parent() {
        refuse_symlink(models)?;
    }
    refuse_symlink(dir)?;
    let targets = [
        dir.join(promote::POLICY_FILE),
        dir.join(promote::PROVENANCE_FILE),
    ];
    for target in &targets {
        refuse_symlink(target)?;
    }
    fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    let contents = [policy.to_vec(), provenance.to_toml()?.into_bytes()];
    let mut staged = Vec::new();
    for (target, bytes) in targets.iter().zip(&contents) {
        let mut tmp = tempfile::NamedTempFile::new_in(dir)
            .with_context(|| format!("could not create a temporary file in {}", dir.display()))?;
        tmp.write_all(bytes)
            .and_then(|()| tmp.as_file().sync_all())
            .with_context(|| format!("could not write {}", target.display()))?;
        staged.push((tmp, target));
    }
    for (tmp, target) in staged {
        tmp.persist(target)
            .with_context(|| format!("could not replace {}", target.display()))?;
    }
    println!(
        "✅ Promoted to {} (sha256 {})\n   Commit {} and {} in solo-core.",
        targets[0].display(),
        &provenance.sha256[..12],
        promote::POLICY_FILE,
        promote::PROVENANCE_FILE
    );
    Ok(())
}

fn promote_file(args: &PromoteArgs) -> Result<()> {
    let file = args.file.as_ref().expect("checked by the caller");
    let Some(name) = &args.name else {
        bail!("--file needs --name, the folder under solo-core/models/ (e.g. rl-k1-walk)");
    };
    let dir = model_dir(name)?;
    let bytes = fs::read(file).with_context(|| format!("could not read {}", file.display()))?;
    let source = file.file_name().map_or_else(
        || file.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let mut provenance = promote::Provenance::for_file(&source, &bytes, runs::stamp(runs::now()));
    if let Some(run_id) = &args.run_id {
        provenance.run_id = run_id.clone();
    } else {
        println!("⚠️  No --run-id: provenance.toml will not say which run this policy comes from.");
    }
    write_promoted(&dir, &bytes, &provenance)
}

fn promote_run(args: &PromoteArgs) -> Result<()> {
    let target = mlflow::Target::parse(args.run.as_deref().unwrap_or_default())?;
    let config = Config::load()?;
    let cluster_uri = config
        .hpc
        .as_ref()
        .and_then(|hpc| hpc.env.get(mlflow::URI_ENV))
        .map(String::as_str);
    let access = mlflow::Access::from_vars(|name| config.local.var(name), cluster_uri)?;
    // Fail before the download if solo-core is missing or the name is bad.
    config.require_repo("solo-core")?;
    if let Some(name) = &args.name {
        promote::check_name(name)?;
    }

    // The client blocks, so it gets its own thread and Ctrl+C can still stop the command.
    let runtime = runtime()?;
    let download =
        runtime.spawn_blocking(move || promote::fetch(&mlflow::Client::new(access), &target));
    let result = runtime.block_on(interrupt::cancellable(async {
        download.await.context("the download crashed")?
    }));
    runtime.shutdown_background();
    let policy = result?;

    match policy.run.status.as_str() {
        "FINISHED" => {}
        "RUNNING" => println!("⚠️  The run is still running, its policy may not be the final one."),
        status => println!("⚠️  The run ended as {status}, its policy may not be fully trained."),
    }
    let name = match (args.name.as_deref(), policy.run.task()) {
        (Some(name), _) => name,
        (None, "") => bail!("the run has no solo.task tag, choose the folder with --name"),
        (None, task) => task,
    };
    let provenance = promote::Provenance::for_run(&policy, runs::stamp(runs::now()));
    write_promoted(&model_dir(name)?, &policy.bytes, &provenance)
}

/// Moves `new` to `target`, replacing whatever was at `target`. False if `new` is missing.
fn replace_with(new: &Path, target: &Path) -> Result<bool> {
    match fs::symlink_metadata(new) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err).with_context(|| format!("could not read {}", new.display())),
    }
    match fs::symlink_metadata(target) {
        Ok(old) if old.is_dir() => fs::remove_dir_all(target),
        Ok(_) => fs::remove_file(target),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
    .with_context(|| format!("could not remove the old {}", target.display()))?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    fs::rename(new, target)
        .with_context(|| format!("could not move the results to {}", target.display()))?;
    Ok(true)
}

/// Runs `script` (which writes a `.tar.gz` to stdout) on the cluster and unpacks it into
/// `dest`. Returns the compressed size.
async fn download(cluster: &Cluster, script: &str, dest: &Path) -> Result<u64> {
    let mut archive = tempfile::tempfile().context("could not create a temporary file")?;
    let mut stderr = Vec::new();
    let status = cluster
        .session
        .exec_streaming(script, None, &mut archive, &mut stderr)
        .await?;
    if status != 0 {
        bail!(
            "packing the run on the cluster failed: {}",
            String::from_utf8_lossy(&stderr).trim()
        );
    }
    let size = archive.metadata().map(|m| m.len()).unwrap_or(0);
    use std::io::Seek;
    archive.rewind()?;
    fs::create_dir_all(dest).with_context(|| format!("could not create {}", dest.display()))?;
    tar::Archive::new(flate2::read::GzDecoder::new(archive))
        .unpack(dest)
        .with_context(|| format!("could not unpack into {}", dest.display()))?;
    Ok(size)
}

async fn clean(cluster: &Cluster, args: &CleanArgs) -> Result<()> {
    let listing = cluster.listing().await?;
    let rules = CleanRules {
        now: runs::now(),
        older_than: runs::parse_duration(&args.older_than)?,
        keep: args.keep,
        task: args.task.as_deref(),
    };
    let selected = runs::select_for_clean(&listing, &rules);
    let active = listing
        .runs
        .iter()
        .filter(|run| listing.is_active(run))
        .count();

    if selected.is_empty() {
        println!(
            "Nothing to clean ({} run(s) on the cluster, {active} active; keeping runs newer than {} and the newest {} per task).",
            listing.runs.len(),
            args.older_than,
            args.keep
        );
        return Ok(());
    }

    let what = if args.venv_only {
        "the .venv of"
    } else {
        "everything in"
    };
    println!("Will delete {what} {} run(s):", selected.len());
    let now = rules.now;
    for run in &selected {
        let when = run
            .started()
            .map_or_else(String::new, |t| runs::age(now, t));
        let note = if run.job_id().is_none() {
            "  (never submitted)"
        } else {
            ""
        };
        println!("  {}  {when}{note}", run.name());
    }
    if active > 0 {
        println!("({active} run(s) with active jobs are left alone.)");
    }
    if args.dry_run {
        return Ok(());
    }
    if !args.yes {
        if !ui::is_interactive() {
            bail!("pass --yes to delete without a prompt");
        }
        let confirmed = dialoguer::Confirm::new()
            .with_prompt("Delete them?")
            .default(false)
            .interact()
            .unwrap_or(false);
        if !confirmed {
            println!("Nothing deleted.");
            return Ok(());
        }
    }

    let script = runs::clean_script(cluster.root(), &selected, args.venv_only);
    let output = cluster.sh(&script).await?;
    print!("{}", output.stdout);
    io::stdout().flush()?;
    output.check("deleting runs")?;
    Ok(())
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pulled_results_replace_the_old_ones() {
        let dir = tempfile::tempdir().unwrap();
        let new = dir.path().join("staging/tasks/a/out");
        let target = dir.path().join("tasks/a/out");
        fs::create_dir_all(&new).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(new.join("1.npz"), "new").unwrap();
        fs::write(target.join("1.npz"), "old").unwrap();
        fs::write(target.join("stale.npz"), "old").unwrap();

        assert!(replace_with(&new, &target).unwrap());
        assert_eq!(fs::read_to_string(target.join("1.npz")).unwrap(), "new");
        assert!(!target.join("stale.npz").exists());
        assert!(!new.exists());

        let missing = dir.path().join("staging/tasks/a/missing");
        assert!(!replace_with(&missing, &target).unwrap());
        assert!(
            target.join("1.npz").exists(),
            "a missing result leaves the old one"
        );
    }

    #[test]
    fn local_runs_get_the_quoted_command_and_the_task_env() {
        let dir = tempfile::tempdir().unwrap();
        let task_dir = dir.path().join("tasks/embed");
        fs::create_dir_all(&task_dir).unwrap();
        fs::write(dir.path().join("slurm.sbatch"), "").unwrap();
        fs::write(
            dir.path().join(task::DEFAULTS_FILE),
            "template = \"slurm.sbatch\"\n[slurm]\npartition = \"p\"\n",
        )
        .unwrap();
        fs::write(
            task_dir.join(task::TASK_FILE),
            "command = \"python embed.py\"\n[env]\nSOLO_RUN_ID = \"mine\"\nX = \"1\"\n",
        )
        .unwrap();
        let task = task::load(dir.path(), "embed").unwrap();

        let args = ["--dataset".to_owned(), "my frames".to_owned()];
        assert_eq!(
            full_command(&task, &args).unwrap(),
            "python embed.py --dataset 'my frames'"
        );
        assert_eq!(
            local_argv(&task, &args).unwrap(),
            ["python", "embed.py", "--dataset", "my frames"]
        );
        let env = local_env(&task, "abc123");
        assert_eq!(env["SOLO_TASK"], "embed");
        assert_eq!(env["SOLO_GIT_SHA"], "abc123");
        assert_eq!(env["SOLO_RUN_ID"], "mine", "the task's [env] wins");
        assert_eq!(env["X"], "1");
    }

    #[test]
    fn sizes_are_readable() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(2048), "2.0 KB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MB");
    }
}
