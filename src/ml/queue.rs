//! How busy a Slurm partition is and when it is likely to have room again.
//!
//! `sinfo` says what is in use right now. `squeue` says when running jobs reach their time
//! limit and when Slurm plans to start the waiting ones. [`Partition::forecast`] combines
//! both. All times are the cluster's local time, as Slurm prints them.

use std::collections::BTreeSet;

use anyhow::{Context, Result, bail};

use super::runs::{parse_stamp, stamp};

/// Fields and widths for `sinfo -O`. Slurm pads and cuts every field to its width.
const NODE_FIELDS: [(&str, usize); 8] = [
    ("NodeList", 40),
    ("Available", 10),
    ("StateLong", 20),
    ("CPUsState", 30),
    ("AllocMem", 15),
    ("Memory", 15),
    ("Gres", 120),
    ("GresUsed", 120),
];

/// Fields and widths for `squeue -O`.
const JOB_FIELDS: [(&str, usize); 15] = [
    ("JobArrayID", 24),
    ("Partition", 40),
    ("UserName", 32),
    ("State", 14),
    ("StartTime", 22),
    ("EndTime", 22),
    ("NodeList", 200),
    ("NumNodes", 8),
    ("NumTasks", 8),
    ("NumCPUs", 8),
    ("tres-alloc", 200),
    ("tres-per-job", 60),
    ("tres-per-node", 60),
    ("tres-per-task", 60),
    ("Reason", 60),
];

fn format_arg(fields: &[(&str, usize)]) -> String {
    fields
        .iter()
        .map(|(name, width)| format!("{name}:{width}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Lists the partition's nodes. `partition` must be a safe name.
pub fn sinfo_command(partition: &str) -> String {
    format!("sinfo -h -N -p {partition} -O {}", format_arg(&NODE_FIELDS))
}

/// Lists the partition's jobs, array tasks one by one. `partition` must be a safe name.
pub fn squeue_command(partition: &str) -> String {
    format!(
        "SLURM_TIME_FORMAT=standard squeue -h -r -p {partition} -O {}",
        format_arg(&JOB_FIELDS)
    )
}

/// Lists the jobs on `nodes` from every partition. The names must be safe.
pub fn squeue_nodes_command(nodes: &[&str]) -> String {
    format!(
        "SLURM_TIME_FORMAT=standard squeue -h -r -w {} -O {}",
        nodes.join(","),
        format_arg(&JOB_FIELDS)
    )
}

/// Prints the cluster's local time in the format Slurm uses.
pub const DATE_COMMAND: &str = "date +%Y-%m-%dT%H:%M:%S";

/// Cuts a line into its fixed-width fields.
fn columns<const N: usize>(line: &str, fields: &[(&str, usize); N]) -> [String; N] {
    let mut chars = line.chars();
    fields.map(|(_, width)| {
        let field: String = chars.by_ref().take(width).collect();
        field.trim().to_owned()
    })
}

/// Seconds for a time like `2026-12-22T15:30:00`; `None` for `N/A` and the like.
pub fn parse_time(text: &str) -> Option<i64> {
    let compact = text.trim().replace(['-', ':'], "").replace('T', "-");
    (compact.len() == 15)
        .then(|| parse_stamp(&compact))
        .flatten()
}

/// `15:30`, with the date in front if it is not the day of `now`.
pub fn show_time(now: i64, time: i64) -> String {
    let text = stamp(time);
    let clock = format!("{}:{}", &text[9..11], &text[11..13]);
    if text[..8] == stamp(now)[..8] {
        clock
    } else {
        format!("{}-{}-{} {clock}", &text[..4], &text[4..6], &text[6..8])
    }
}

/// `2d 3h`, `2h 10m` or `5m`.
pub fn show_duration(secs: i64) -> String {
    let minutes = (secs.max(0) + 59) / 60;
    let (days, hours, mins) = (minutes / 1440, minutes / 60 % 24, minutes % 60);
    match (days, hours) {
        (0, 0) => format!("{mins}m"),
        (0, _) => format!("{hours}h {mins}m"),
        _ => format!("{days}d {hours}h"),
    }
}

/// Names in a Slurm host list like `gpu[1-2,07],login1`. Empty if it can't be read.
fn expand_hosts(list: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    let mut rest = list.trim();
    while !rest.is_empty() {
        let end = rest.find([',', '[']).unwrap_or(rest.len());
        let prefix = &rest[..end];
        if !rest[end..].starts_with('[') {
            hosts.push(prefix.to_owned());
            rest = rest[end..].trim_start_matches(',');
            continue;
        }
        let Some((ranges, after)) = rest[end + 1..].split_once(']') else {
            return Vec::new();
        };
        let suffix_end = after.find(',').unwrap_or(after.len());
        let suffix = &after[..suffix_end];
        for range in ranges.split(',') {
            let (from, to) = range.split_once('-').unwrap_or((range, range));
            let (Ok(first), Ok(last)) = (from.parse::<u32>(), to.parse::<u32>()) else {
                return Vec::new();
            };
            let width = from.len();
            hosts.extend((first..=last).map(|n| format!("{prefix}{n:0width$}{suffix}")));
        }
        rest = after[suffix_end..].trim_start_matches(',');
    }
    hosts
}

/// Number of GPUs in a list like `gpu:a100:2(IDX:0-1)`, `gres/gpu:1` or `gres/gpu=1`.
fn count_gpus(list: &str) -> u32 {
    // Drop `(IDX:0,2)` and `(S:0-1)` first, they may contain commas.
    let mut depth = 0;
    let plain: String = list
        .chars()
        .filter(|c| {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    return false;
                }
                _ => {}
            }
            depth == 0
        })
        .collect();
    plain
        .split(',')
        .filter_map(|item| {
            let parts: Vec<&str> = item.trim().split([':', '/', '=']).collect();
            parts
                .contains(&"gpu")
                .then(|| parts.last().and_then(|n| n.parse().ok()).unwrap_or(1))
        })
        .sum()
}

/// What the partition is measured in: GPUs, or CPUs if it has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Gpu,
    Cpu,
}

impl Unit {
    pub fn name(self) -> &'static str {
        match self {
            Unit::Gpu => "GPU",
            Unit::Cpu => "CPU",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    pub state: String,
    /// The partition is `up`. A partition that is down can still list idle nodes.
    pub partition_up: bool,
    pub gpus: u32,
    pub gpus_used: u32,
    pub cpus: u32,
    pub cpus_used: u32,
    /// All memory is given to jobs, so nothing more can start here.
    memory_full: bool,
}

impl Node {
    /// Whether Slurm starts jobs on this node (not down, draining, reserved, ...).
    pub fn usable(&self) -> bool {
        // Suffixes: `*` not responding, `$` maintenance; `~`, `#`, `-` and others are fine.
        let state = self.state.to_ascii_lowercase();
        self.partition_up
            && !state.contains(['*', '$'])
            && ["idle", "mixed", "allocated", "completing", "planned"]
                .contains(&state.trim_end_matches(|c: char| !c.is_ascii_alphabetic()))
    }

    pub fn total(&self, unit: Unit) -> u32 {
        match unit {
            Unit::Gpu => self.gpus,
            Unit::Cpu => self.cpus,
        }
    }

    pub fn used(&self, unit: Unit) -> u32 {
        match unit {
            Unit::Gpu => self.gpus_used,
            Unit::Cpu => self.cpus_used,
        }
    }

    /// What a new job could get here now. A free GPU is no use without a CPU and memory.
    pub fn free(&self, unit: Unit) -> u32 {
        // Slurm starts nothing on a node while a job on it is completing (suffix `+`).
        let state = self.state.to_ascii_lowercase();
        if state.starts_with("completing") || state.contains('+') {
            return 0;
        }
        if !self.usable() || self.memory_full || self.cpus_used >= self.cpus {
            return 0;
        }
        self.total(unit).saturating_sub(self.used(unit))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub id: String,
    pub partition: String,
    pub user: String,
    pub state: String,
    /// For waiting jobs: when Slurm plans to start it, if it has a plan.
    pub start: Option<i64>,
    /// Time limit reached, counted from `start`.
    pub end: Option<i64>,
    pub gpus: u32,
    pub cpus: u32,
    /// Where it runs, empty for waiting jobs.
    pub nodes: Vec<String>,
    pub reason: String,
}

impl Job {
    pub fn pending(&self) -> bool {
        self.state == "PENDING"
    }

    /// Waits for something other than room in the partition.
    pub fn held(&self) -> bool {
        self.pending()
            && (self.reason.starts_with("JobHeld") || self.reason.starts_with("Dependency"))
    }

    pub fn amount(&self, unit: Unit) -> u32 {
        match unit {
            Unit::Gpu => self.gpus,
            Unit::Cpu => self.cpus,
        }
    }
}

/// When the partition has room for another job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Forecast {
    /// There is room now. `until`: when waiting jobs are planned to fill it.
    Now { until: Option<i64> },
    /// The first time something is free, by Slurm's plan and the time limits.
    At { time: i64, until: Option<i64> },
    /// No node accepts jobs.
    Unavailable,
    /// Busy, and the jobs' end times are not known.
    Unknown,
}

/// When a waiting job is expected to run.
#[derive(Debug)]
struct Planned {
    start: i64,
    end: i64,
    amount: u32,
}

#[derive(Debug)]
pub struct Partition {
    pub name: String,
    pub now: i64,
    pub unit: Unit,
    pub nodes: Vec<Node>,
    /// Running jobs by end time, then waiting jobs by planned start.
    pub jobs: Vec<Job>,
    /// Waiting jobs with a planned start, see [`Partition::plan`].
    planned: Vec<Planned>,
}

impl Partition {
    /// Reads the output of [`DATE_COMMAND`], [`sinfo_command`] and [`squeue_command`].
    /// `squeue` may be followed by the output of [`squeue_nodes_command`], which adds the
    /// jobs of other partitions that run on the same nodes.
    pub fn parse(name: &str, date: &str, sinfo: &str, squeue: &str) -> Result<Self> {
        let now =
            parse_time(date).with_context(|| format!("unexpected date output: {}", date.trim()))?;
        let lines = |text: &str| -> Vec<String> {
            text.lines()
                .filter(|line| !line.trim().is_empty())
                .map(str::to_owned)
                .collect()
        };
        let nodes = lines(sinfo)
            .iter()
            .map(|line| parse_node(line))
            .collect::<Result<Vec<_>>>()?;
        let mut jobs = lines(squeue)
            .iter()
            .map(|line| parse_job(line))
            .collect::<Result<Vec<_>>>()?;
        let mut seen = BTreeSet::new();
        jobs.retain(|job| seen.insert(job.id.clone()));
        jobs.sort_by_key(|job| {
            let time = if job.pending() { job.start } else { job.end };
            (job.pending(), time.unwrap_or(i64::MAX))
        });
        let unit = if nodes.iter().any(|node| node.gpus > 0) {
            Unit::Gpu
        } else {
            Unit::Cpu
        };
        let mut partition = Self {
            name: name.to_owned(),
            now,
            unit,
            nodes,
            jobs,
            planned: Vec::new(),
        };
        partition.plan();
        Ok(partition)
    }

    pub fn total(&self) -> u32 {
        let usable = self.nodes.iter().filter(|node| node.usable());
        usable.map(|node| node.total(self.unit)).sum()
    }

    pub fn free(&self) -> u32 {
        self.nodes.iter().map(|node| node.free(self.unit)).sum()
    }

    pub fn running(&self) -> impl Iterator<Item = &Job> {
        self.jobs.iter().filter(|job| !job.pending())
    }

    pub fn waiting(&self) -> impl Iterator<Item = &Job> {
        self.jobs.iter().filter(|job| job.pending())
    }

    /// Running jobs of other partitions on this partition's nodes.
    pub fn foreign(&self) -> impl Iterator<Item = &Job> {
        self.running().filter(|job| job.partition != self.name)
    }

    /// GPUs (or CPUs) in use on nodes that accept jobs, but not by any job listed so far.
    pub fn unexplained(&self) -> u32 {
        self.unexplained_in(self.unit)
    }

    /// Nodes that other partitions' jobs seem to use too.
    pub fn shared_nodes(&self) -> Vec<&str> {
        if self.unexplained_in(Unit::Gpu) + self.unexplained_in(Unit::Cpu) == 0 {
            return Vec::new();
        }
        self.nodes.iter().map(|node| node.name.as_str()).collect()
    }

    fn unexplained_in(&self, unit: Unit) -> u32 {
        let usable = self.nodes.iter().filter(|node| node.usable());
        usable
            .map(|node| {
                let on_node = self.running().filter(|job| job.nodes.contains(&node.name));
                let explained: u32 = on_node
                    .map(|job| job.amount(unit).div_ceil(job.nodes.len() as u32))
                    .sum();
                node.used(unit).saturating_sub(explained)
            })
            .sum()
    }

    /// Waiting jobs that compete for room but that Slurm has not planned yet.
    pub fn unplanned(&self) -> usize {
        self.waiting()
            .filter(|job| !job.held() && job.start.is_none())
            .count()
    }

    /// End of a running job. One past its time limit is about to be stopped.
    fn end_of(&self, job: &Job) -> i64 {
        job.end.unwrap_or(i64::MAX).max(self.now)
    }

    /// What running jobs leave free at `time`, node by node: a GPU only counts if its node
    /// also has a CPU and memory. Usage that no listed job explains (jobs of another
    /// partition, or jobs we may not see) never ends.
    fn left_by_running(&self, time: i64) -> u32 {
        let usable = self.nodes.iter().filter(|node| node.usable());
        usable
            .map(|node| {
                let (mut gpus, mut cpus) = (node.gpus_used, node.cpus_used);
                let mut memory_full = node.memory_full;
                for job in self.running() {
                    if job.nodes.contains(&node.name) && self.end_of(job) <= time {
                        let share = job.nodes.len() as u32;
                        gpus = gpus.saturating_sub(job.gpus.div_ceil(share));
                        cpus = cpus.saturating_sub(job.cpus.div_ceil(share));
                        memory_full = false;
                    }
                }
                if memory_full || cpus >= node.cpus {
                    return 0;
                }
                let used = match self.unit {
                    Unit::Gpu => gpus,
                    Unit::Cpu => cpus,
                };
                node.total(self.unit).saturating_sub(used)
            })
            .sum()
    }

    /// What running jobs and the waiting jobs planned so far leave free at `time`.
    fn free_at(&self, time: i64) -> u32 {
        let planned = self.planned.iter();
        let taken: u32 = planned
            .filter(|job| job.start <= time && time < job.end)
            .map(|job| job.amount)
            .sum();
        self.left_by_running(time).saturating_sub(taken)
    }

    /// Times at which something is released, in order.
    fn releases(&self) -> Vec<i64> {
        let mut times: Vec<i64> = self
            .running()
            .map(|job| self.end_of(job))
            .chain(self.planned.iter().map(|job| job.end))
            .filter(|end| *end < i64::MAX)
            .collect();
        times.sort_unstable();
        times
    }

    /// Fills `planned` from the starts Slurm planned. Slurm gives all waiting tasks of an
    /// array the start of the first one, so a job that doesn't fit then is moved to the
    /// next time it does.
    fn plan(&mut self) {
        let waiting: Vec<(i64, i64, u32)> = self
            .waiting()
            .filter_map(|job| {
                let start = job.start?;
                let length = job.end.map_or(i64::MAX, |end| end - start);
                Some((start.max(self.now), length, job.amount(self.unit)))
            })
            .collect();
        for (planned, length, amount) in waiting {
            let start = std::iter::once(planned)
                .chain(self.releases().into_iter().filter(|time| *time > planned))
                .find(|time| self.free_at(*time) >= amount)
                // It never fits by this model, so trust Slurm.
                .unwrap_or(planned);
            self.planned.push(Planned {
                start,
                end: start.saturating_add(length),
                amount,
            });
        }
    }

    pub fn forecast(&self) -> Forecast {
        if self.total() == 0 {
            return Forecast::Unavailable;
        }
        // The next planned start after `time` that leaves nothing free.
        let filled_after = |time: i64| {
            self.planned
                .iter()
                .map(|job| job.start)
                .filter(|start| *start > time && self.free_at(*start) == 0)
                .min()
        };
        if self.free() > 0 {
            return Forecast::Now {
                until: filled_after(self.now),
            };
        }
        self.releases()
            .into_iter()
            .find(|time| self.free_at(*time) > 0)
            .map_or(Forecast::Unknown, |time| Forecast::At {
                time,
                until: filled_after(time),
            })
    }

    /// When every job of this partition is done, if all of them have an end.
    pub fn all_done(&self) -> Option<i64> {
        let own = self.running().filter(|job| job.partition == self.name);
        let running = own.map(|job| self.end_of(job));
        let planned = self.planned.iter().map(|job| job.end);
        running
            .chain(planned)
            .max()
            .filter(|end| *end < i64::MAX && self.unplanned() == 0)
    }
}

fn parse_node(line: &str) -> Result<Node> {
    let [
        name,
        available,
        state,
        cpus,
        alloc_mem,
        memory,
        gres,
        gres_used,
    ] = columns(line, &NODE_FIELDS);
    // Allocated/idle/other/total
    let cpu_counts: Vec<u32> = cpus.split('/').filter_map(|n| n.parse().ok()).collect();
    let [cpus_used, _, _, cpus] = cpu_counts[..] else {
        bail!("unexpected sinfo output: {}", line.trim());
    };
    let memory: Option<u64> = memory.parse().ok();
    let alloc_mem: Option<u64> = alloc_mem.parse().ok();
    Ok(Node {
        name,
        state,
        partition_up: available == "up",
        gpus: count_gpus(&gres),
        gpus_used: count_gpus(&gres_used),
        cpus,
        cpus_used,
        memory_full: matches!((alloc_mem, memory), (Some(a), Some(m)) if m > 0 && a >= m),
    })
}

fn parse_job(line: &str) -> Result<Job> {
    let [
        id,
        partition,
        user,
        state,
        start,
        end,
        node_list,
        nodes,
        tasks,
        cpus,
        alloc,
        per_job,
        per_node,
        per_task,
        reason,
    ] = columns(line, &JOB_FIELDS);
    if id.is_empty() || state.is_empty() {
        bail!("unexpected squeue output: {}", line.trim());
    }
    let count = |text: &str| text.parse::<u32>().unwrap_or(1);
    // `tres-alloc` only has GPUs if the cluster accounts for them, otherwise use what the
    // job asked for. A job sets one of the three.
    let gpus = alloc
        .split(',')
        .find_map(|item| item.strip_prefix("gres/gpu="))
        .and_then(|n| n.parse().ok())
        .or_else(|| Some(count_gpus(&per_job)).filter(|n| *n > 0))
        .or_else(|| Some(count_gpus(&per_node) * count(&nodes)).filter(|n| *n > 0))
        .unwrap_or_else(|| count_gpus(&per_task) * count(&tasks));
    Ok(Job {
        start: parse_time(&start),
        end: parse_time(&end),
        gpus,
        cpus: count(&cpus),
        nodes: expand_hosts(&node_list),
        id,
        partition,
        user,
        state,
        reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-12-22T13:00:00\n";

    fn row<const N: usize>(fields: &[(&str, usize); N], values: [&str; N]) -> String {
        let mut line: String = fields
            .iter()
            .zip(values)
            .map(|((_, width), value)| format!("{value:width$}"))
            .collect();
        line.push('\n');
        line
    }

    fn node(name: &str, state: &str, cpus: &str, used: u32) -> String {
        let used = format!("gpu:a100:{used}(IDX:0,1)");
        row(
            &NODE_FIELDS,
            [
                name,
                "up",
                state,
                cpus,
                "2048",
                "16000",
                "gpu:a100:2(S:0-1)",
                &used,
            ],
        )
    }

    fn job(id: &str, state: &str, start: &str, end: &str, gpus: &str) -> String {
        let time = |t: &str| match t {
            "" => "N/A".to_owned(),
            t => format!("2026-12-22T{t}:00"),
        };
        row(
            &JOB_FIELDS,
            [
                id,
                "robocup",
                "me",
                state,
                &time(start),
                &time(end),
                if state == "PENDING" { "" } else { "g1" },
                "1",
                "1",
                "1",
                "cpu=1,mem=1G,node=1,billing=1",
                "N/A",
                gpus,
                "N/A",
                "None",
            ],
        )
    }

    fn at(clock: &str) -> i64 {
        parse_time(&format!("2026-12-22T{clock}:00")).unwrap()
    }

    fn parse(sinfo: &str, squeue: &str) -> Partition {
        Partition::parse("robocup", NOW, sinfo, squeue).unwrap()
    }

    #[test]
    fn counts_gpus_in_every_notation() {
        assert_eq!(count_gpus("gpu:a100:2(IDX:0,1)"), 2);
        assert_eq!(count_gpus("gpu:a100:1(S:0),gpu:v100:3,shard:8"), 4);
        assert_eq!(count_gpus("gres/gpu:1"), 1);
        assert_eq!(count_gpus("gres:gpu"), 1);
        assert_eq!(count_gpus("(null)"), 0);
        assert_eq!(count_gpus("N/A"), 0);
    }

    #[test]
    fn shows_times() {
        let now = at("13:00");
        assert_eq!(show_time(now, at("15:30")), "15:30");
        assert_eq!(show_time(now, at("15:30") + 86_400), "2026-12-23 15:30");
        assert_eq!(parse_time("N/A"), None);
        assert_eq!(show_duration(0), "0m");
        assert_eq!(show_duration(61), "2m");
        assert_eq!(show_duration(7800), "2h 10m");
        assert_eq!(show_duration(90_000), "1d 1h");
    }

    #[test]
    fn free_partition() {
        let p = parse(&node("g1", "idle", "0/8/0/8", 0), "");
        assert_eq!((p.free(), p.total()), (2, 2));
        assert_eq!(p.forecast(), Forecast::Now { until: None });
    }

    #[test]
    fn busy_until_the_first_time_limit() {
        let sinfo = node("g1", "mixed", "2/6/0/8", 2);
        let squeue = job("2", "RUNNING", "12:00", "16:00", "gres/gpu:1")
            + &job("1", "RUNNING", "12:00", "14:00", "gres/gpu:1");
        let p = parse(&sinfo, &squeue);
        assert_eq!(p.jobs[0].id, "1", "sorted by end");
        assert_eq!(
            p.forecast(),
            Forecast::At {
                time: at("14:00"),
                until: None
            }
        );
        assert_eq!(p.all_done(), Some(at("16:00")));
    }

    #[test]
    fn planned_jobs_take_the_first_slots() {
        let sinfo = node("g1", "mixed", "2/6/0/8", 2);
        let running = job("1", "RUNNING", "12:00", "14:00", "gres/gpu:1")
            + &job("2", "RUNNING", "12:00", "15:00", "gres/gpu:1");
        let squeue = running.clone() + &job("3", "PENDING", "14:00", "18:00", "gres/gpu:1");
        assert_eq!(
            parse(&sinfo, &squeue).forecast(),
            Forecast::At {
                time: at("15:00"),
                until: None
            }
        );
        // A job for both GPUs starts at 15:00, so the one free from 14:00 is a gap.
        let squeue = running + &job("3", "PENDING", "15:00", "18:00", "gres/gpu:2");
        assert_eq!(
            parse(&sinfo, &squeue).forecast(),
            Forecast::At {
                time: at("14:00"),
                until: Some(at("15:00"))
            }
        );
    }

    #[test]
    fn array_tasks_that_do_not_fit_at_once_run_in_turns() {
        let sinfo = node("g1", "mixed", "2/6/0/8", 2);
        let mut squeue = job("1", "RUNNING", "12:00", "14:00", "gres/gpu:2");
        for id in ["2_0", "2_1", "2_2", "2_3"] {
            squeue += &job(id, "PENDING", "14:00", "15:00", "gres/gpu:1");
        }
        let p = parse(&sinfo, &squeue);
        assert_eq!(p.all_done(), Some(at("16:00")));
        assert_eq!(
            p.forecast(),
            Forecast::At {
                time: at("16:00"),
                until: None
            }
        );
    }

    #[test]
    fn expands_host_lists() {
        assert_eq!(
            expand_hosts("gpu[1-2,07],login1"),
            ["gpu1", "gpu2", "gpu07", "login1"]
        );
        assert_eq!(expand_hosts("n[1-2]-ib,m"), ["n1-ib", "n2-ib", "m"]);
        assert!(expand_hosts("").is_empty());
        assert!(expand_hosts("gpu[1-").is_empty());
    }

    #[test]
    fn a_partition_that_is_down_is_unavailable() {
        let sinfo = node("g1", "idle", "0/8/0/8", 0).replace("up  ", "down");
        assert_eq!(parse(&sinfo, "").forecast(), Forecast::Unavailable);
    }

    #[test]
    fn completing_nodes_take_nothing_new_yet() {
        for state in ["completing", "mixed+"] {
            let sinfo = node("g1", state, "1/7/0/8", 1);
            assert_eq!(parse(&sinfo, "").free(), 0, "{state}");
        }
    }

    #[test]
    fn jobs_of_other_partitions_explain_used_gpus() {
        let sinfo = node("g1", "mixed", "2/6/0/8", 2);
        let own = job("1", "RUNNING", "12:00", "16:00", "gres/gpu:1");
        let other =
            job("2", "RUNNING", "12:00", "14:00", "gres/gpu:1").replace("robocup", "short  ");
        let p = parse(&sinfo, &own);
        assert_eq!((p.unexplained(), p.shared_nodes()), (1, vec!["g1"]));

        // `squeue -w` lists the partition's own job again.
        let p = parse(&sinfo, &(own.clone() + &own + &other));
        assert_eq!((p.unexplained(), p.running().count()), (0, 2));
        assert_eq!(
            p.foreign().map(|j| j.id.as_str()).collect::<Vec<_>>(),
            ["2"]
        );
        assert_eq!(p.all_done(), Some(at("16:00")), "only its own jobs");
        assert_eq!(
            p.forecast(),
            Forecast::At {
                time: at("14:00"),
                until: None
            }
        );
    }

    #[test]
    fn jobs_on_draining_nodes_do_not_release_usable_gpus() {
        let sinfo = node("g1", "mixed", "2/6/0/8", 2) + &node("g2", "draining", "1/7/0/8", 2);
        let squeue = job("1", "RUNNING", "12:00", "14:00", "gres/gpu:2").replace("g1 ", "g2 ");
        assert_eq!(parse(&sinfo, &squeue).forecast(), Forecast::Unknown);
    }

    #[test]
    fn a_node_needs_gpu_and_cpu_at_the_same_time() {
        // g1: a CPU job blocks both GPUs until 18:00. g2: its GPUs are used until 18:00,
        // and the CPUs that are released at 14:00 don't help.
        let sinfo = node("g1", "allocated", "8/0/0/8", 0) + &node("g2", "allocated", "8/0/0/8", 2);
        let cpus = |line: String, node: &str, n: &str| {
            let at = JOB_FIELDS.iter().take(9).map(|(_, w)| w).sum::<usize>();
            let line = line.replace("g1 ", &format!("{node} "));
            format!("{}{n}{}", &line[..at], &line[at + 1..])
        };
        let squeue = cpus(job("1", "RUNNING", "12:00", "18:00", "N/A"), "g1", "8")
            + &cpus(
                job("2", "RUNNING", "12:00", "18:00", "gres/gpu:2"),
                "g2",
                "1",
            )
            + &cpus(job("3", "RUNNING", "12:00", "14:00", "N/A"), "g2", "7");
        assert_eq!(
            parse(&sinfo, &squeue).forecast(),
            Forecast::At {
                time: at("18:00"),
                until: None
            }
        );
    }

    #[test]
    fn overdue_jobs_end_any_moment() {
        let sinfo = node("g1", "mixed", "1/7/0/8", 2);
        let squeue = job("1", "COMPLETING", "10:00", "12:59", "gres/gpu:2");
        assert_eq!(
            parse(&sinfo, &squeue).forecast(),
            Forecast::At {
                time: at("13:00"),
                until: None
            }
        );
    }

    #[test]
    fn unseen_jobs_and_missing_ends_are_unknown() {
        let sinfo = node("g1", "mixed", "2/6/0/8", 2);
        assert_eq!(parse(&sinfo, "").forecast(), Forecast::Unknown);
        let squeue = job("1", "RUNNING", "12:00", "", "gres/gpu:2");
        let p = parse(&sinfo, &squeue);
        assert_eq!(p.forecast(), Forecast::Unknown);
        assert_eq!(p.all_done(), None);
    }

    #[test]
    fn only_nodes_that_accept_jobs_count() {
        for state in ["down*", "drained", "draining", "idle*", "maint", "reserved"] {
            let p = parse(&node("g1", state, "0/8/0/8", 0), "");
            assert_eq!(p.forecast(), Forecast::Unavailable, "{state}");
        }
        assert_eq!(parse(&node("g1", "idle~", "0/8/0/8", 0), "").free(), 2);
    }

    #[test]
    fn a_gpu_without_a_free_cpu_is_not_free() {
        let sinfo = node("g1", "allocated", "8/0/0/8", 1);
        let squeue = job("1", "RUNNING", "12:00", "14:00", "gres/gpu:1");
        let p = parse(&sinfo, &squeue);
        assert_eq!(p.free(), 0);
        assert_eq!(
            p.forecast(),
            Forecast::At {
                time: at("14:00"),
                until: None
            }
        );
    }

    #[test]
    fn waiting_jobs_without_a_plan_are_counted_unless_held() {
        let waiting = job("4", "PENDING", "", "", "gres/gpu:1");
        let held = waiting.replace("None", "JobHeldUser").replacen('4', "5", 1);
        let p = parse(
            &node("g1", "idle", "0/8/0/8", 0),
            &(waiting.clone() + &held),
        );
        assert_eq!(p.waiting().count(), 2);
        assert_eq!(p.unplanned(), 1);
    }

    #[test]
    fn unexpected_output_is_an_error() {
        assert!(Partition::parse("p", "", "", "").is_err());
        assert!(Partition::parse("p", NOW, "what\n", "").is_err());
        assert!(Partition::parse("p", NOW, "", "what\n").is_err());
    }
}
