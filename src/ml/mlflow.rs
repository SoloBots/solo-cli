//! Reads runs and their artifacts from an MLflow tracking server over its REST API.
//!
//! Access comes from the environment variables that MLflow's own clients use, see
//! [`Access::from_vars`]. The training jobs tag their runs with `solo.task`,
//! `solo.run_id`, `solo.git_sha` and `solo.slurm_job_id` (solo-ml-common in solo-ml).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use ureq::tls::{RootCerts, TlsConfig};

use super::is_safe_name;
use super::runs::parse_stamp;

pub const URI_ENV: &str = "MLFLOW_TRACKING_URI";
pub const USERNAME_ENV: &str = "MLFLOW_TRACKING_USERNAME";
pub const PASSWORD_ENV: &str = "MLFLOW_TRACKING_PASSWORD";
pub const TOKEN_ENV: &str = "MLFLOW_TRACKING_TOKEN";

/// Larger than any policy; a limit so that a wrong answer can't fill the memory.
const MAX_ARTIFACT: u64 = 512 * 1024 * 1024;
/// Runs outside the cluster have this run id instead of a unique one.
const LOCAL_RUN: &str = "local";

/// Where the server is and how to log in.
#[derive(Clone, PartialEq, Eq)]
pub struct Access {
    uri: String,
    authorization: Option<String>,
}

impl Access {
    /// Reads `MLFLOW_TRACKING_URI` and, if the server needs a login,
    /// `MLFLOW_TRACKING_USERNAME` and `MLFLOW_TRACKING_PASSWORD`, or `MLFLOW_TRACKING_TOKEN`.
    /// `cluster_uri` is the server the cluster jobs use, only for the error message.
    pub fn from_vars(
        var: impl Fn(&str) -> Option<String>,
        cluster_uri: Option<&str>,
    ) -> Result<Self> {
        let var = |name| {
            var(name)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let Some(uri) = var(URI_ENV) else {
            let example = cluster_uri.unwrap_or("https://mlflow.example.org");
            let note = if cluster_uri.is_some() {
                "\nThat is the server your cluster jobs log to."
            } else {
                ""
            };
            bail!(
                "{URI_ENV} is not set, so solo does not know your MLflow server. \
                 Set it in config.toml (`solo config path`):\n  \
                 [local.env]\n  \
                 {URI_ENV} = \"{example}\"\n\
                 or in your shell with `export {URI_ENV}={example}`.{note}\n\
                 If the server needs a login, also set {USERNAME_ENV} and {PASSWORD_ENV}, \
                 or {TOKEN_ENV}."
            );
        };
        if !uri.starts_with("http://") && !uri.starts_with("https://") {
            bail!("{URI_ENV} is `{uri}`, but it must be the http(s):// address of a server");
        }
        // Same precedence as MLflow's Python client.
        let authorization = match (var(USERNAME_ENV), var(PASSWORD_ENV), var(TOKEN_ENV)) {
            (Some(user), Some(password), _) => {
                let login =
                    base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
                Some(format!("Basic {login}"))
            }
            (_, _, Some(token)) => Some(format!("Bearer {token}")),
            (Some(_), None, None) => bail!("{USERNAME_ENV} is set, but {PASSWORD_ENV} is not"),
            (None, Some(_), None) => bail!("{PASSWORD_ENV} is set, but {USERNAME_ENV} is not"),
            (None, None, None) => None,
        };
        Ok(Self {
            uri: uri.trim_end_matches('/').to_owned(),
            authorization,
        })
    }
}

/// Never shows the login.
impl fmt::Debug for Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Access")
            .field("uri", &self.uri)
            .finish_non_exhaustive()
    }
}

/// What the user typed to name a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// MLflow's own run id, 32 hex digits.
    Mlflow(String),
    /// solo's run id (the run's name in MLflow) or the start of it, maybe with the task.
    Solo {
        task: Option<String>,
        prefix: String,
    },
    /// A Slurm job id.
    Job(String),
    /// The newest run of a task.
    Task(String),
}

impl Target {
    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        if text.len() == 32 && text.chars().all(|c| c.is_ascii_hexdigit()) {
            return Ok(Self::Mlflow(text.to_ascii_lowercase()));
        }
        let (task, id) = match text.split_once('/') {
            Some((task, id)) => (Some(task), id),
            None => (None, text),
        };
        // Names go into MLflow filters, so nothing that could end a quoted string.
        if !is_safe_name(id) || task.is_some_and(|t| !is_safe_name(t)) {
            bail!(
                "`{text}` is not a run. Use an MLflow run id, <task>/<run id>, a run id, \
                 a task name or a Slurm job id"
            );
        }
        let id = id.to_owned();
        Ok(if let Some(task) = task {
            Self::Solo {
                task: Some(task.to_owned()),
                prefix: id,
            }
        } else if id.chars().all(|c| c.is_ascii_digit()) {
            Self::Job(id)
        } else if is_run_id_start(&id) {
            Self::Solo {
                task: None,
                prefix: id,
            }
        } else {
            Self::Task(id)
        })
    }
}

/// `YYYYmmdd-...`, how every run id starts, as opposed to a task name.
fn is_run_id_start(text: &str) -> bool {
    parse_stamp(text).is_some()
        || text
            .split_once('-')
            .is_some_and(|(date, _)| date.len() == 8 && date.chars().all(|c| c.is_ascii_digit()))
}

/// A run in MLflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    /// MLflow's run id.
    pub id: String,
    pub name: String,
    /// `RUNNING`, `FINISHED`, `FAILED`, `KILLED`, ...
    pub status: String,
    deleted: bool,
    tags: BTreeMap<String, String>,
}

impl Run {
    #[cfg(test)]
    pub fn for_test(id: &str, tags: &[(&str, &str)]) -> Self {
        Self {
            id: id.to_owned(),
            name: String::new(),
            status: "FINISHED".to_owned(),
            deleted: false,
            tags: tags
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        }
    }

    pub fn tag(&self, name: &str) -> &str {
        self.tags.get(name).map_or("", String::as_str)
    }

    pub fn task(&self) -> &str {
        self.tag("solo.task")
    }

    /// solo's run id.
    pub fn solo_id(&self) -> &str {
        self.tag("solo.run_id")
    }

    /// How to show the run to the user.
    pub fn title(&self) -> String {
        match (self.task(), self.solo_id()) {
            ("", _) | (_, "") => format!("{} ({})", self.name, self.id),
            (task, id) => format!("{task}/{id}"),
        }
    }
}

#[derive(Deserialize)]
struct RawRun {
    info: RawInfo,
    #[serde(default)]
    data: RawData,
}

#[derive(Deserialize)]
struct RawInfo {
    run_id: String,
    #[serde(default)]
    run_name: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    lifecycle_stage: String,
}

#[derive(Deserialize, Default)]
struct RawData {
    #[serde(default)]
    tags: Vec<RawTag>,
}

#[derive(Deserialize)]
struct RawTag {
    key: String,
    #[serde(default)]
    value: String,
}

impl From<RawRun> for Run {
    fn from(raw: RawRun) -> Self {
        Self {
            id: raw.info.run_id,
            name: raw.info.run_name,
            status: raw.info.status,
            deleted: raw.info.lifecycle_stage == "deleted",
            tags: raw
                .data
                .tags
                .into_iter()
                .map(|t| (t.key, t.value))
                .collect(),
        }
    }
}

#[derive(Deserialize)]
struct Experiment {
    experiment_id: String,
}

/// Talks to the server. Calls block, see [`fetch`](super::promote::fetch) for its caller.
pub struct Client {
    access: Access,
    agent: ureq::Agent,
}

impl Client {
    pub fn new(access: Access) -> Self {
        // Deprecated for lack of post-quantum algorithms, but `ring` needs no C toolchain
        // for the release builds (like russh here).
        #[allow(deprecated)]
        let crypto = rustls::crypto::ring::default_provider();
        let tls = TlsConfig::builder()
            .unversioned_rustls_crypto_provider(Arc::new(crypto))
            // The system's certificates, so a university's own CA works too.
            .root_certs(RootCerts::PlatformVerifier)
            .build();
        let agent = ureq::Agent::config_builder()
            .tls_config(tls)
            // Error answers have a message worth showing.
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .timeout_global(Some(Duration::from_secs(600)))
            .build()
            .new_agent();
        Self { access, agent }
    }

    /// Finds the run that `target` names.
    pub fn find_run(&self, target: &Target) -> Result<Run> {
        let run = match target {
            Target::Mlflow(id) => self.run_by_id(id)?,
            Target::Solo { task, prefix } => {
                let experiments = match task {
                    Some(task) => vec![self.experiment(task)?],
                    None => self.experiments()?,
                };
                let filter = format!("tags.`solo.run_id` LIKE '{prefix}%'");
                let runs = self.search(&experiments, &filter, 1000)?;
                pick_by_prefix(runs, prefix)?
            }
            Target::Job(job) => {
                let filter = format!("tags.`solo.slurm_job_id` = '{job}'");
                self.search(&self.experiments()?, &filter, 1)?
                    .into_iter()
                    .next()
                    .with_context(|| format!("no run in MLflow has Slurm job id {job}"))?
            }
            Target::Task(task) => {
                let filter = format!("tags.`solo.run_id` != '{LOCAL_RUN}'");
                self.search(&[self.experiment(task)?], &filter, 1)?
                    .into_iter()
                    .next()
                    .with_context(|| format!("task `{task}` has no cluster runs in MLflow"))?
            }
        };
        if run.deleted {
            bail!("{} was deleted in MLflow", run.title());
        }
        Ok(run)
    }

    fn run_by_id(&self, id: &str) -> Result<Run> {
        #[derive(Deserialize)]
        struct Answer {
            run: RawRun,
        }
        let answer: Option<Answer> = self.get("runs/get", &[("run_id", id)])?;
        Ok(answer
            .with_context(|| format!("MLflow has no run with id {id}"))?
            .run
            .into())
    }

    /// The experiment of a task has the task's name.
    fn experiment(&self, task: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct Answer {
            experiment: Experiment,
        }
        let answer: Option<Answer> =
            self.get("experiments/get-by-name", &[("experiment_name", task)])?;
        Ok(answer
            .with_context(|| format!("MLflow has no experiment `{task}`, so no runs of that task"))?
            .experiment
            .experiment_id)
    }

    fn experiments(&self) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Answer {
            #[serde(default)]
            experiments: Vec<Experiment>,
            #[serde(default)]
            next_page_token: String,
        }
        let mut ids = Vec::new();
        let mut page = String::new();
        loop {
            let mut body = json!({"max_results": 1000});
            if !page.is_empty() {
                body["page_token"] = page.into();
            }
            let answer: Answer = self.post("experiments/search", &body)?;
            ids.extend(answer.experiments.into_iter().map(|e| e.experiment_id));
            page = answer.next_page_token;
            if page.is_empty() {
                return Ok(ids);
            }
        }
    }

    /// Runs that match `filter`, newest first.
    fn search(&self, experiments: &[String], filter: &str, limit: u32) -> Result<Vec<Run>> {
        #[derive(Deserialize)]
        struct Answer {
            #[serde(default)]
            runs: Vec<RawRun>,
        }
        if experiments.is_empty() {
            return Ok(Vec::new());
        }
        let answer: Answer = self.post(
            "runs/search",
            &json!({
                "experiment_ids": experiments,
                "filter": filter,
                "max_results": limit,
                "order_by": ["attributes.start_time DESC"],
            }),
        )?;
        Ok(answer.runs.into_iter().map(Run::from).collect())
    }

    /// Downloads one artifact file, or returns `None` if the run does not have it.
    pub fn artifact(&self, run: &Run, path: &str) -> Result<Option<Vec<u8>>> {
        #[derive(Deserialize)]
        struct File {
            path: String,
            #[serde(default)]
            is_dir: bool,
            // A number or, as protobuf writes 64-bit ones, a string.
            #[serde(default)]
            file_size: Value,
        }
        #[derive(Deserialize)]
        struct Answer {
            #[serde(default)]
            files: Vec<File>,
        }
        // Ask for the list first: a missing file is a plain server error on download.
        let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
        let listing: Option<Answer> =
            self.get("artifacts/list", &[("run_id", &run.id), ("path", folder)])?;
        let Some(file) = listing
            .into_iter()
            .flat_map(|l| l.files)
            .find(|f| f.path == path && !f.is_dir)
        else {
            return Ok(None);
        };

        // The server fetches the file from wherever it stores artifacts.
        let url = format!("{}/get-artifact", self.access.uri);
        let request = self
            .agent
            .get(&url)
            .query("path", path)
            .query("run_uuid", &run.id);
        let mut response = self.send(|auth| match auth {
            Some(auth) => request.header("Authorization", auth).call(),
            None => request.call(),
        })?;
        if !response.status().is_success() {
            let status = response.status();
            let text = response.body_mut().read_to_string().unwrap_or_default();
            return Err(self.failure(status.as_u16(), &text))
                .with_context(|| format!("could not download {path}"));
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(MAX_ARTIFACT)
            .read_to_vec()
            .with_context(|| format!("could not download {path}"))?;
        let size = file
            .file_size
            .as_u64()
            .or_else(|| file.file_size.as_str()?.parse().ok());
        if let Some(size) = size
            && size != bytes.len() as u64
        {
            bail!(
                "MLflow sent {} bytes of {path}, but the file has {size}",
                bytes.len()
            );
        }
        Ok(Some(bytes))
    }

    /// Calls a GET endpoint. `None` means that what was asked for does not exist.
    fn get<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        query: &[(&str, &str)],
    ) -> Result<Option<T>> {
        let request = self
            .agent
            .get(self.api_url(endpoint))
            .query_pairs(query.iter().copied());
        let response = self.send(|auth| match auth {
            Some(auth) => request.header("Authorization", auth).call(),
            None => request.call(),
        })?;
        self.read(response)
    }

    fn post<T: DeserializeOwned>(&self, endpoint: &str, body: &Value) -> Result<T> {
        let request = self.agent.post(self.api_url(endpoint));
        let response = self.send(|auth| match auth {
            Some(auth) => request.header("Authorization", auth).send_json(body),
            None => request.send_json(body),
        })?;
        self.read(response)?
            .with_context(|| format!("{} did not find {endpoint}", self.access.uri))
    }

    fn api_url(&self, endpoint: &str) -> String {
        format!("{}/api/2.0/mlflow/{endpoint}", self.access.uri)
    }

    fn send(
        &self,
        call: impl FnOnce(Option<&str>) -> Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<ureq::http::Response<ureq::Body>> {
        call(self.access.authorization.as_deref()).with_context(|| {
            format!(
                "could not reach MLflow at {} (from {URI_ENV})",
                self.access.uri
            )
        })
    }

    fn read<T: DeserializeOwned>(
        &self,
        mut response: ureq::http::Response<ureq::Body>,
    ) -> Result<Option<T>> {
        let status = response.status();
        let text = response
            .body_mut()
            .read_to_string()
            .context("MLflow's answer broke off")?;
        if status.is_success() {
            return serde_json::from_str(&text).map(Some).with_context(|| {
                format!(
                    "{} did not answer like an MLflow server, check {URI_ENV}",
                    self.access.uri
                )
            });
        }
        if error_field(&text, "error_code") == "RESOURCE_DOES_NOT_EXIST" {
            return Ok(None);
        }
        Err(self.failure(status.as_u16(), &text))
    }

    /// The error for an unsuccessful HTTP answer.
    fn failure(&self, status: u16, body: &str) -> anyhow::Error {
        let uri = &self.access.uri;
        let message = error_field(body, "message");
        match status {
            401 if self.access.authorization.is_none() => anyhow::anyhow!(
                "MLflow at {uri} needs a login. Set {USERNAME_ENV} and {PASSWORD_ENV}, \
                 or {TOKEN_ENV}"
            ),
            401 => anyhow::anyhow!(
                "MLflow at {uri} rejected the login, check {USERNAME_ENV} and {PASSWORD_ENV}, \
                 or {TOKEN_ENV}"
            ),
            403 => anyhow::anyhow!("MLflow at {uri} does not let you read this run (HTTP 403)"),
            404 if message.is_empty() => anyhow::anyhow!(
                "{uri} answered HTTP 404, not like an MLflow server, check {URI_ENV}"
            ),
            _ if message.is_empty() => anyhow::anyhow!("MLflow at {uri} answered HTTP {status}"),
            _ => anyhow::anyhow!("MLflow at {uri} answered HTTP {status}: {message}"),
        }
    }
}

/// A text field of MLflow's JSON error answer, or empty.
fn error_field(body: &str, field: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get(field)?.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The run whose id is `prefix` or starts with it. `runs` is newest first: a requeued job
/// could have several MLflow runs with the same solo run id, then the newest counts.
fn pick_by_prefix(runs: Vec<Run>, prefix: &str) -> Result<Run> {
    // LIKE treats `_` as a wildcard, so check again.
    let mut runs: Vec<Run> = runs
        .into_iter()
        .filter(|run| run.solo_id().starts_with(prefix))
        .collect();
    if runs.iter().any(|run| run.solo_id() == prefix) {
        runs.retain(|run| run.solo_id() == prefix);
    }
    let mut titles: Vec<String> = runs.iter().map(Run::title).collect();
    titles.sort();
    titles.dedup();
    match titles.len() {
        0 => bail!("no run in MLflow matches `{prefix}`"),
        1 => Ok(runs.remove(0)),
        n => {
            titles.truncate(10);
            bail!(
                "`{prefix}` matches {n} runs, give more of the run id:\n  {}",
                titles.join("\n  ")
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access(vars: &[(&str, &str)], cluster_uri: Option<&str>) -> Result<Access> {
        Access::from_vars(
            |name| {
                vars.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            },
            cluster_uri,
        )
    }

    #[test]
    fn a_missing_uri_is_explained() {
        let err = access(&[(URI_ENV, " ")], None).unwrap_err().to_string();
        assert!(err.contains("MLFLOW_TRACKING_URI is not set"), "{err}");
        assert!(err.contains("MLFLOW_TRACKING_PASSWORD"), "{err}");
        let err = access(&[], Some("https://ml.hu")).unwrap_err().to_string();
        assert!(
            err.contains("export MLFLOW_TRACKING_URI=https://ml.hu"),
            "{err}"
        );
        assert!(access(&[(URI_ENV, "file:///mlruns")], None).is_err());
    }

    #[test]
    fn logins_come_from_the_environment() {
        let uri = (URI_ENV, "https://ml.hu/");
        let open = access(&[uri], None).unwrap();
        assert_eq!(
            (open.uri.as_str(), open.authorization),
            ("https://ml.hu", None)
        );
        let login = [
            uri,
            (USERNAME_ENV, "me"),
            (PASSWORD_ENV, "pw"),
            (TOKEN_ENV, "t"),
        ];
        let basic = access(&login, None).unwrap();
        assert_eq!(basic.authorization.as_deref(), Some("Basic bWU6cHc="));
        assert!(!format!("{basic:?}").contains("bWU6cHc="));
        let token = access(&[uri, (TOKEN_ENV, "t")], None).unwrap();
        assert_eq!(token.authorization.as_deref(), Some("Bearer t"));
        let err = access(&login[..2], None).unwrap_err().to_string();
        assert!(err.contains("MLFLOW_TRACKING_PASSWORD is not"), "{err}");
    }

    #[test]
    fn targets() {
        let solo = |task: Option<&str>, prefix: &str| Target::Solo {
            task: task.map(str::to_owned),
            prefix: prefix.to_owned(),
        };
        let id = "f411b017b522408997a9f3777bcb4fc9";
        assert_eq!(Target::parse(id).unwrap(), Target::Mlflow(id.into()));
        assert_eq!(
            Target::parse("1704208").unwrap(),
            Target::Job("1704208".into())
        );
        assert_eq!(
            Target::parse("20261217-12").unwrap(),
            solo(None, "20261217-12")
        );
        assert_eq!(
            Target::parse("rl-k1-walk/20261217").unwrap(),
            solo(Some("rl-k1-walk"), "20261217")
        );
        assert_eq!(
            Target::parse("rl-k1-walk").unwrap(),
            Target::Task("rl-k1-walk".into())
        );
        assert!(Target::parse("x' OR 1").is_err());
        assert!(Target::parse("").is_err());
    }

    fn run(id: &str, task: &str, solo_id: &str) -> Run {
        Run::for_test(id, &[("solo.task", task), ("solo.run_id", solo_id)])
    }

    #[test]
    fn prefixes_must_name_one_run() {
        let runs = vec![
            run("3", "walk", "20261217-12-b"),
            run("2", "walk", "20261217-12-a"),
            run("1", "walk", "20261217-12-a"),
        ];
        assert_eq!(
            pick_by_prefix(runs.clone(), "20261217-12-a").unwrap().id,
            "2"
        );
        let err = pick_by_prefix(runs.clone(), "20261217")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("matches 2 runs") && err.contains("walk/20261217-12-b"),
            "{err}"
        );
        assert!(pick_by_prefix(runs, "2025").is_err());
        // An exact id wins over a longer one that starts with it.
        let runs = vec![
            run("2", "walk", "20261217-12-abc"),
            run("1", "walk", "20261217-12-ab"),
        ];
        assert_eq!(pick_by_prefix(runs, "20261217-12-ab").unwrap().id, "1");
    }
}
