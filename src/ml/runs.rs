//! Runs on the cluster: `<root>/runs/<task>/<run id>/`.
//!
//! Each run folder holds a snapshot of solo-ml, the rendered `job.sbatch`, the job's
//! `train.log` and a marker file written by solo after a successful `sbatch`:
//!
//! ```toml
//! task = "yolo-ball-dummy"
//! run_id = "20261210-210000-abc12345"
//! job_id = "123456"
//! submitted = 1796936400
//! git_sha = "abc12345"
//! command = "python train.py --epochs 3"
//! ```
//!
//! The job script adds `.solo-exit` with the exit code when it ends.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::is_safe_name;
use crate::robot::ssh::quote;

pub const MARKER_FILE: &str = ".solo-run.toml";
pub const EXIT_FILE: &str = ".solo-exit";
pub const LOG_FILE: &str = "train.log";
pub const SCRIPT_FILE: &str = "job.sbatch";

/// Contents of the marker file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Marker {
    pub task: String,
    pub run_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub job_id: String,
    pub submitted: i64,
    pub git_sha: String,
    pub command: String,
    /// Added by the listing script from `.solo-exit`, never written to the marker.
    #[serde(skip_serializing)]
    pub exit_code: Option<i64>,
}

/// One run folder on the cluster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub task: String,
    pub run_id: String,
    /// `None` when the folder has no marker: the upload or `sbatch` failed.
    pub marker: Option<Marker>,
}

impl Run {
    /// `<task>/<run id>`, the name users type.
    pub fn name(&self) -> String {
        format!("{}/{}", self.task, self.run_id)
    }

    pub fn job_id(&self) -> Option<&str> {
        self.marker
            .as_ref()
            .map(|m| m.job_id.as_str())
            .filter(|id| !id.is_empty())
    }

    /// Unix time the run was submitted, or when its folder name says it was created.
    pub fn started(&self) -> Option<i64> {
        self.marker
            .as_ref()
            .map(|m| m.submitted)
            .filter(|t| *t > 0)
            .or_else(|| parse_stamp(&self.run_id))
    }

    pub fn dir(&self, root: &str) -> String {
        run_dir(root, &self.task, &self.run_id)
    }
}

pub fn runs_root(root: &str) -> String {
    format!("{}/runs", root.trim_end_matches('/'))
}

pub fn run_dir(root: &str, task: &str, run_id: &str) -> String {
    format!("{}/{task}/{run_id}", runs_root(root))
}

/// Shell script that prints every run and the user's active jobs, for [`parse_listing`].
pub fn listing_script(root: &str) -> String {
    let runs = quote(&runs_root(root));
    format!(
        r#"echo "@@squeue"
squeue -h -u "$USER" -o '%F|%T|%Z' || echo "@@squeue-failed"
if cd {runs} 2>/dev/null; then
  for d in */*/; do
    d=${{d%/}}
    [ -d "$d" ] || continue
    echo "@@run $d"
    [ -f "$d/{MARKER_FILE}" ] && cat "$d/{MARKER_FILE}" && echo
    if [ -f "$d/{EXIT_FILE}" ]; then
      c=$(head -c 16 "$d/{EXIT_FILE}" | tr -cd '0-9')
      [ -n "$c" ] && echo "exit_code = $c"
    fi
  done
fi
"#
    )
}

/// What the listing script found.
#[derive(Debug, Default)]
pub struct Listing {
    pub runs: Vec<Run>,
    /// Active jobs of the user (pending, running, ...), by job id. Array jobs are listed
    /// under their parent id.
    pub active: BTreeMap<String, String>,
    /// Working directories of the active jobs, so a run whose marker is missing still
    /// counts as active while its job runs.
    pub active_dirs: Vec<String>,
}

pub fn parse_listing(output: &str) -> Result<Listing> {
    let mut listing = Listing::default();
    let mut squeue_ok = false;
    let mut section: Option<&str> = None;
    let mut current: Option<(String, String, String)> = None; // task, run id, marker text

    let finish = |current: Option<(String, String, String)>, runs: &mut Vec<Run>| {
        if let Some((task, run_id, text)) = current {
            let marker = if text.trim().is_empty() {
                None
            } else {
                toml::from_str::<Marker>(&text).ok()
            };
            runs.push(Run {
                task,
                run_id,
                marker,
            });
        }
    };

    for line in output.lines() {
        if line == "@@squeue" {
            section = Some("squeue");
            squeue_ok = true;
            continue;
        }
        if line == "@@squeue-failed" {
            squeue_ok = false;
            continue;
        }
        if let Some(path) = line.strip_prefix("@@run ") {
            finish(current.take(), &mut listing.runs);
            section = Some("run");
            if let Some((task, run_id)) = path.split_once('/')
                && is_safe_name(task)
                && is_safe_name(run_id)
            {
                current = Some((task.to_owned(), run_id.to_owned(), String::new()));
            }
            continue;
        }
        match section {
            Some("squeue") => {
                let mut parts = line.trim().splitn(3, '|');
                if let (Some(id), Some(state)) = (parts.next(), parts.next()) {
                    // An array job has one row per task; RUNNING wins over PENDING.
                    let entry = listing.active.entry(id.to_owned()).or_default();
                    if entry.is_empty() || state == "RUNNING" {
                        *entry = state.to_owned();
                    }
                    if let Some(dir) = parts.next().filter(|d| !d.is_empty()) {
                        listing.active_dirs.push(dir.to_owned());
                    }
                }
            }
            Some("run") => {
                if let Some((_, _, text)) = current.as_mut() {
                    text.push_str(line);
                    text.push('\n');
                }
            }
            _ => {}
        }
    }
    finish(current.take(), &mut listing.runs);

    if !squeue_ok {
        bail!(
            "could not ask Slurm for your jobs (squeue failed), so it is unclear which runs are active"
        );
    }
    listing
        .runs
        .sort_by(|a, b| (a.started(), &a.run_id).cmp(&(b.started(), &b.run_id)));
    Ok(listing)
}

impl Listing {
    pub fn is_active(&self, run: &Run) -> bool {
        if run.job_id().is_some_and(|id| self.active.contains_key(id)) {
            return true;
        }
        let suffix = format!("/runs/{}/{}", run.task, run.run_id);
        let inside = format!("{suffix}/");
        self.active_dirs
            .iter()
            .any(|dir| dir.ends_with(&suffix) || dir.contains(&inside))
    }

    /// Finds the run a user means:
    ///
    /// * nothing: the newest run,
    /// * a number: the run with that Slurm job id,
    /// * `<task>/<run id>` (or a prefix of the run id),
    /// * `<task>`: the newest run of that task.
    pub fn resolve(&self, target: Option<&str>) -> Result<&Run> {
        let Some(target) = target.map(str::trim).filter(|t| !t.is_empty()) else {
            return self
                .runs
                .last()
                .context("there are no runs on the cluster yet");
        };
        if target.chars().all(|c| c.is_ascii_digit()) {
            return self
                .runs
                .iter()
                .find(|run| run.job_id() == Some(target))
                .with_context(|| format!("no run has Slurm job id {target}"));
        }
        if let Some((task, prefix)) = target.split_once('/') {
            let matches: Vec<&Run> = self
                .runs
                .iter()
                .filter(|run| run.task == task && run.run_id.starts_with(prefix))
                .collect();
            return match matches.as_slice() {
                [run] => Ok(run),
                [] => bail!("no run matches `{target}`, see `solo ml status`"),
                _ => bail!(
                    "`{target}` matches {} runs, give more of the run id",
                    matches.len()
                ),
            };
        }
        self.runs
            .iter()
            .rfind(|run| run.task == target)
            .with_context(|| format!("task `{target}` has no runs on the cluster"))
    }
}

/// Which runs `solo ml clean` removes.
#[derive(Debug, Clone)]
pub struct CleanRules<'a> {
    pub now: i64,
    /// Only runs that started at least this many seconds ago.
    pub older_than: i64,
    /// Always keep this many of the newest runs of each task.
    pub keep: usize,
    pub task: Option<&'a str>,
}

/// The runs to remove, oldest first. Active jobs are never selected.
pub fn select_for_clean<'r>(listing: &'r Listing, rules: &CleanRules) -> Vec<&'r Run> {
    let mut by_task: BTreeMap<&str, Vec<&Run>> = BTreeMap::new();
    for run in &listing.runs {
        if rules.task.is_none_or(|task| task == run.task) {
            by_task.entry(&run.task).or_default().push(run);
        }
    }
    let mut selected = Vec::new();
    for runs in by_task.values() {
        // `runs` is oldest first; skip the newest `keep`.
        let candidates = runs.len().saturating_sub(rules.keep);
        for run in &runs[..candidates] {
            let old_enough = run
                .started()
                .is_none_or(|started| rules.now - started >= rules.older_than);
            if old_enough && !listing.is_active(run) {
                selected.push(*run);
            }
        }
    }
    selected.sort_by_key(|run| run.started());
    selected
}

/// Shell script that deletes `runs` (or only their `.venv`). It asks Slurm again right
/// before deleting and skips any run whose job is active (by job id or by working
/// directory), or that got submitted since it was selected. If Slurm cannot be asked,
/// nothing is deleted. The script fails if any deletion fails.
pub fn clean_script(root: &str, runs: &[&Run], venv_only: bool) -> String {
    let mut script = String::from(
        r#"set -u
active=$(squeue -h -u "$USER" -o '%F|%Z') || { echo "squeue failed, nothing was deleted" >&2; exit 1; }
job_active() { printf '%s\n' "$active" | awk -F'|' -v j="$1" '$1 == j { f = 1 } END { exit !f }'; }
dir_in_use() { printf '%s\n' "$active" | awk -F'|' -v d="$1" '$2 == d || index($2, d "/") == 1 { f = 1 } END { exit !f }'; }
failed=0
"#,
    );
    for run in runs {
        let dir = run.dir(root);
        let (target, shown) = if venv_only {
            (format!("{dir}/.venv"), format!("{}/.venv", run.name()))
        } else {
            (dir.clone(), run.name())
        };
        let job_check = match run.job_id() {
            Some(id) => format!(
                "job_active {id}; then echo \"skipped {name} (job {id} is active)\"\nelif ",
                id = quote(id),
                name = run.name()
            ),
            // Selected without a marker: skip it if it got submitted in the meantime.
            None => format!(
                "[ -f {marker} ]; then echo \"skipped {name} (submitted in the meantime)\"\nelif ",
                marker = quote(&format!("{dir}/{MARKER_FILE}")),
                name = run.name()
            ),
        };
        script.push_str(&format!(
            "if {job_check}dir_in_use {dir}; then echo \"skipped {name} (a job runs in it)\"\n\
             elif rm -rf -- {target}; then echo \"removed {shown}\"\n\
             else echo \"could not remove {shown}\" >&2; failed=1\nfi\n",
            dir = quote(&dir),
            name = run.name(),
            target = quote(&target),
        ));
    }
    // Drop task folders that are empty now; non-empty ones stay.
    script.push_str(&format!(
        "rmdir {}/*/ 2>/dev/null\nexit $failed\n",
        quote(&runs_root(root))
    ));
    script
}

/// Unix time now.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// `YYYYmmdd-HHMMSS` in UTC, the start of every run id.
pub fn stamp(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// Reads the time back from a run id that starts with [`stamp`].
pub fn parse_stamp(run_id: &str) -> Option<i64> {
    fn digits(s: &str) -> Option<&str> {
        s.chars().all(|c| c.is_ascii_digit()).then_some(s)
    }
    let date = digits(run_id.get(0..8)?)?;
    if run_id.get(8..9)? != "-" {
        return None;
    }
    let time = digits(run_id.get(9..15)?)?;
    let num = |s: &str| s.parse::<i64>().ok();
    let (y, m, d) = (num(&date[0..4])?, num(&date[4..6])?, num(&date[6..8])?);
    let (hh, mm, ss) = (num(&time[0..2])?, num(&time[2..4])?, num(&time[4..6])?);
    Some(days_from_civil(y, m, d) * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// Parses durations like `30m`, `12h`, `7d` or `2w` into seconds.
pub fn parse_duration(text: &str) -> Result<i64> {
    let text = text.trim();
    let invalid = || format!("`{text}` is not a duration, use e.g. 12h, 7d or 2w");
    let unit = text.chars().last().with_context(invalid)?;
    let number = &text[..text.len() - unit.len_utf8()];
    let unit_secs: i64 = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86_400,
        'w' => 7 * 86_400,
        _ => bail!(invalid()),
    };
    let number: u32 = number.parse().with_context(invalid)?;
    Ok(i64::from(number) * unit_secs)
}

/// "3d ago", "5h ago", ...
pub fn age(now: i64, then: i64) -> String {
    let secs = (now - then).max(0);
    match secs {
        0..60 => format!("{secs}s ago"),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86_400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86_400),
    }
}

// Howard Hinnant's date algorithms.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const LISTING: &str = r#"@@squeue
1003|RUNNING|/lustre/me/runs/yolo/20261209-100000-cccc3333/tasks/yolo
2000|PENDING|/lustre/me/runs/rl/20261203-100000-eeee5555/tasks/rl
2000|RUNNING|/lustre/me/runs/rl/20261203-100000-eeee5555/tasks/rl
@@run yolo/20261201-100000-aaaa1111
task = "yolo"
run_id = "20261201-100000-aaaa1111"
job_id = "1001"
submitted = 1796119200
git_sha = "aaaa1111"
command = "python train.py"

exit_code = 0
@@run yolo/20261205-100000-bbbb2222
@@run yolo/20261209-100000-cccc3333
task = "yolo"
run_id = "20261209-100000-cccc3333"
job_id = "1003"
submitted = 1796810400
git_sha = "cccc3333"
command = "python train.py"

@@run rl/20261202-100000-dddd4444
task = "rl"
run_id = "20261202-100000-dddd4444"
job_id = "1002"
submitted = 1796205600
git_sha = "dddd4444"
command = "python train.py"

@@run bad/../etc
"#;

    #[test]
    fn stamps_round_trip() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(stamp(1_796_936_400), "20261210-210000");
        assert_eq!(parse_stamp("20261210-210000-abc"), Some(1_796_936_400));
        assert_eq!(parse_stamp("2026121-x"), None);
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration("7d").unwrap(), 7 * 86_400);
        assert_eq!(parse_duration("12h").unwrap(), 12 * 3600);
        assert_eq!(parse_duration("0d").unwrap(), 0);
        assert!(parse_duration("7").is_err());
        assert!(parse_duration("xd").is_err());
        assert!(parse_duration("1µ").is_err());
        assert!(parse_duration("-1d").is_err());
        assert!(parse_duration("9223372036854775807d").is_err());
    }

    #[test]
    fn parses_the_listing() {
        let listing = parse_listing(LISTING).unwrap();
        let names: Vec<String> = listing.runs.iter().map(Run::name).collect();
        assert_eq!(
            names,
            vec![
                "yolo/20261201-100000-aaaa1111",
                "rl/20261202-100000-dddd4444",
                "yolo/20261205-100000-bbbb2222",
                "yolo/20261209-100000-cccc3333",
            ]
        );
        assert_eq!(listing.runs[0].marker.as_ref().unwrap().exit_code, Some(0));
        assert!(listing.runs[2].marker.is_none());
        assert!(listing.is_active(&listing.runs[3]));
        assert!(!listing.is_active(&listing.runs[0]));
    }

    #[test]
    fn listing_without_squeue_is_an_error() {
        assert!(parse_listing("@@squeue\n@@squeue-failed\n").is_err());
        assert!(parse_listing("").is_err());
    }

    #[test]
    fn resolves_targets() {
        let listing = parse_listing(LISTING).unwrap();
        assert_eq!(
            listing.resolve(None).unwrap().run_id,
            "20261209-100000-cccc3333"
        );
        assert_eq!(listing.resolve(Some("1002")).unwrap().task, "rl");
        assert_eq!(
            listing.resolve(Some("yolo")).unwrap().run_id,
            "20261209-100000-cccc3333"
        );
        assert_eq!(
            listing.resolve(Some("yolo/20261205")).unwrap().run_id,
            "20261205-100000-bbbb2222"
        );
        assert!(listing.resolve(Some("yolo/2026")).is_err(), "ambiguous");
        assert!(listing.resolve(Some("nope")).is_err());
        assert!(listing.resolve(Some("999")).is_err());
    }

    #[test]
    fn clean_never_selects_active_or_kept_runs() {
        let listing = parse_listing(LISTING).unwrap();
        let now = parse_stamp("20261210-100000").unwrap();
        let rules = CleanRules {
            now,
            older_than: 0,
            keep: 0,
            task: None,
        };
        let names: Vec<String> = select_for_clean(&listing, &rules)
            .into_iter()
            .map(Run::name)
            .collect();
        assert_eq!(
            names,
            vec![
                "yolo/20261201-100000-aaaa1111",
                "rl/20261202-100000-dddd4444",
                "yolo/20261205-100000-bbbb2222",
            ],
            "the running job 1003 stays"
        );

        let rules = CleanRules {
            older_than: parse_duration("7d").unwrap(),
            keep: 1,
            ..rules
        };
        let names: Vec<String> = select_for_clean(&listing, &rules)
            .into_iter()
            .map(Run::name)
            .collect();
        assert_eq!(names, vec!["yolo/20261201-100000-aaaa1111"]);

        let rules = CleanRules {
            older_than: 0,
            keep: 0,
            task: Some("rl"),
            ..rules
        };
        assert_eq!(select_for_clean(&listing, &rules).len(), 1);
    }

    #[test]
    fn markerless_runs_are_active_while_a_job_works_in_them() {
        let listing = parse_listing(LISTING).unwrap();
        let orphan = Run {
            task: "rl".into(),
            run_id: "20261203-100000-eeee5555".into(),
            marker: None,
        };
        assert!(listing.is_active(&orphan));
        assert_eq!(listing.active["2000"], "RUNNING", "array rows merge");
        let other = Run {
            run_id: "20261203-100000-eeee5555-dirty".into(),
            ..orphan
        };
        assert!(!listing.is_active(&other));
    }

    /// Runs the clean script against a fake `squeue` and real folders.
    #[cfg(unix)]
    #[test]
    fn clean_script_deletes_only_inactive_runs() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let root = root.to_str().unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let busy = run_dir(root, "rl", "b");
        let squeue = bin.join("squeue");
        std::fs::write(
            &squeue,
            format!(
                "#!/bin/sh\n[ -f {0}/fail ] && exit 1\necho '7|{busy}/tasks/rl'\necho '8|/x'\n",
                tmp.path().display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&squeue, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mk = |task: &str, id: &str, job: &str| {
            let dir = run_dir(root, task, id);
            std::fs::create_dir_all(&dir).unwrap();
            Run {
                task: task.into(),
                run_id: id.into(),
                marker: (!job.is_empty()).then(|| Marker {
                    job_id: job.into(),
                    ..Marker::default()
                }),
            }
        };
        let done = mk("rl", "a", "5");
        let busy_run = mk("rl", "b", "");
        let queued = mk("yolo", "c", "8");
        let queued = Run {
            marker: Some(Marker {
                job_id: "8".into(),
                ..Marker::default()
            }),
            ..queued
        };
        let runs = vec![&done, &busy_run, &queued];
        let script = clean_script(root, &runs, false);
        let run = |script: &str| {
            std::process::Command::new("bash")
                .arg("-c")
                .arg(script)
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .env("USER", "me")
                .output()
                .unwrap()
        };

        std::fs::write(tmp.path().join("fail"), "").unwrap();
        let out = run(&script);
        assert!(!out.status.success());
        assert!(
            Path::new(&done.dir(root)).exists(),
            "nothing deleted without squeue"
        );
        std::fs::remove_file(tmp.path().join("fail")).unwrap();

        let out = run(&script);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!Path::new(&done.dir(root)).exists());
        assert!(Path::new(&busy_run.dir(root)).exists(), "job works in it");
        assert!(Path::new(&queued.dir(root)).exists(), "job 8 is active");
    }

    #[test]
    fn clean_script_guards_each_job() {
        let listing = parse_listing(LISTING).unwrap();
        let runs: Vec<&Run> = listing.runs.iter().take(3).collect();
        let script = clean_script("/lustre/me", &runs, false);
        assert!(script.contains("if job_active '1001'; then"));
        assert!(script.contains("squeue failed, nothing was deleted"));
        assert!(script.contains("exit $failed"));
        assert!(script.contains("rm -rf -- '/lustre/me/runs/yolo/20261201-100000-aaaa1111'"));
        assert!(script.contains("rm -rf -- '/lustre/me/runs/yolo/20261205-100000-bbbb2222'"));
        let venvs = clean_script("/lustre/me", &runs, true);
        assert!(venvs.contains("/20261201-100000-aaaa1111/.venv'"));
    }
}
