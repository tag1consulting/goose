//! Run folders: where the output flags given without a path, and the dashboard's
//! Save report, write a run's files.
//!
//! A run's folder is `--output-dir`, or `goose-runs/<YYYYMMDD-HHMMSS>` from the
//! local time the run started. Goose never writes a run into a folder that
//! already holds files when the run starts: it takes `-2`, `-3` and so on,
//! always counted on the original name. The folder is created as the run
//! starts and holds a `.goose-run` file while the run lasts, so no other run
//! takes the folder. It is removed at the end of the run if the run wrote
//! nothing.

pub(crate) mod answers;

use crate::config::{GooseConfiguration, RUN_FOLDER};
use crate::graph::GraphData;
use crate::logger::{move_goose_log, GooseLogFormat};
#[cfg(feature = "dashboard")]
use crate::metrics::dashboard_snapshot::SnapshotReport;
#[cfg(feature = "dashboard")]
use crate::metrics::MetricsCommand;
use crate::metrics::{load_baseline_file, write_folder_report, GooseMetrics, LoadedReport};
#[cfg(feature = "dashboard")]
use crate::{ControlOutcome, GooseAttackRunState};
use crate::{GooseAttack, GooseError};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::convert::TryFrom;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// The folder run folders go in when `--output-dir` is not given.
pub(crate) const DEFAULT_PARENT: &str = "goose-runs";

/// The HTML report in a run's folder.
pub(crate) const REPORT_HTML: &str = "report.html";
/// The JSON report in a run's folder, also read by `--baseline-file <folder>`.
pub(crate) const REPORT_JSON: &str = "report.json";
/// The Markdown report, which the dashboard renders from the JSON report.
pub(crate) const REPORT_MD: &str = "report.md";

/// The file that reserves a run's folder for its run, so no other process
/// takes the folder.
pub(crate) const RESERVED: &str = ".goose-run";

/// The Goose log in a run's folder.
pub(crate) const GOOSE_LOG: &str = "goose.log";
/// The names of the other logs in a run's folder, before their format's
/// extension.
pub(crate) const LOG_NAMES: [&str; 5] =
    ["requests", "transactions", "scenarios", "errors", "debug"];

/// How a run ended, as its JSON report records it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EndedBy {
    /// The test plan (or `--run-time`) ran to its end.
    Completed,
    /// A Stop from the dashboard or a Controller, or a Controller `shutdown`.
    Stopped,
    /// The killswitch: Ctrl-C, or code calling `trigger_killswitch`.
    Canceled,
    /// Every user exited on its own, for example after `--iterations`.
    UsersExited,
    /// A Gaggle manager lost every one of its workers.
    WorkersLost,
}

/// The record of a run that its JSON report holds beside its metrics. Every
/// field has a default, so a JSON report written before them still loads.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct RunRecord {
    /// The run's `--notes`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default)]
    pub goose_version: String,
    /// The load test's executable name.
    #[serde(default)]
    pub test: String,
    /// When the run started, RFC 3339, UTC.
    #[serde(default)]
    pub started: Option<String>,
    /// When the run ended, RFC 3339, UTC; `None` while it is in progress.
    #[serde(default)]
    pub ended: Option<String>,
    /// How the run ended; `None` while it is in progress.
    #[serde(default)]
    pub ended_by: Option<EndedBy>,
    /// Why the run was canceled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canceled_reason: Option<String>,
    /// Written by Save report now while the run continued; the report at the
    /// end of the run replaces it.
    #[serde(default)]
    pub in_progress: bool,
    /// When the graphs do not cover the whole run: where they start, and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphs_start: Option<GraphsStart>,
    /// A Gaggle manager's workers; absent on a run of one process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gaggle: Option<GaggleRecord>,
}

/// A Gaggle run's workers, as the manager's run record keeps them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct GaggleRecord {
    #[serde(default)]
    pub workers: Vec<GaggleWorkerRecord>,
    /// Logs a worker still held when the manager stopped waiting for them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logs_left: Vec<GaggleLogLeft>,
    /// A worker was lost, or some of a worker's metrics are not in the
    /// results: each such worker's entry says why.
    #[serde(default)]
    pub degraded: bool,
    /// What happened to the Gaggle during the run, oldest first: the newest
    /// [`GaggleRecord::MAX_EVENTS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<GaggleEvent>,
    /// Older events left out of `events`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub events_dropped: u64,
}

/// What a Gaggle event is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GaggleEventKind {
    /// Every worker joined and the run started.
    RunStarted,
    WorkerLost,
    /// The merge left a worker's metrics out.
    WorkerExcluded,
    DeltasRefused,
    WorkerSaturated,
    WorkerLagging,
    /// A worker no longer saturated or lagging.
    WorkerRecovered,
    UsersChanged,
    ThrottleChanged,
    HostChanged,
    /// The throttle's shares were made again over the workers left.
    ThrottleSharesRescaled,
    /// A lost worker's users were moved to the workers left.
    UsersRebalanced,
    Stop,
    Start,
}

/// One thing that happened to a Gaggle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GaggleEvent {
    /// The run's series second it happened in.
    #[serde(default)]
    pub second: u64,
    /// When it happened, RFC 3339, UTC.
    #[serde(default)]
    pub time: String,
    pub kind: GaggleEventKind,
    /// The worker it is about, when it is about one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
    /// What happened, as a short sentence.
    #[serde(default)]
    pub text: String,
}

/// Why a Gaggle worker's figures may not be what they seem, most severe
/// first: the order its report table sorts workers in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GaggleWorkerFlag {
    /// It was lost during the run.
    Lost,
    /// The results leave its metrics out.
    Excluded,
    /// Its own CPU was saturated for a while: it may have capped its load.
    Saturated,
    /// Its metrics arrived late.
    Lagging,
    /// Its rate or p95 was far from the median of the running workers.
    Outlier,
    /// Deltas from it were refused.
    Refused,
    /// Deltas from it, or its final metrics, never arrived.
    Missing,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// Where a Gaggle worker stands: the one state the manager's health model
/// (`gaggle::health`) keeps for each worker, and what its run record says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GaggleWorkerState {
    /// It joined, and has yet to say it is ready to run its share.
    Joining,
    /// It is ready, and waits for the run to start.
    Ready,
    /// It runs its share. A record of 0.19 or step 2 says this of any
    /// worker that had not stopped.
    #[default]
    Running,
    /// It was told to stop, or said its users stopped: its final metrics
    /// follow.
    Stopping,
    /// It stopped and sent its final metrics.
    Finished,
    /// Every one of its users exited (`--iterations`).
    UsersExited,
    /// It was lost: what it sent before stays in the results.
    Lost,
}

impl GaggleWorkerState {
    /// The state as the reports show it.
    pub(crate) fn label(self) -> &'static str {
        match self {
            GaggleWorkerState::Joining => "joining",
            GaggleWorkerState::Ready => "ready",
            GaggleWorkerState::Running => "running",
            GaggleWorkerState::Stopping => "stopping",
            GaggleWorkerState::Finished => "finished",
            GaggleWorkerState::UsersExited => "users exited",
            GaggleWorkerState::Lost => "lost",
        }
    }
}

/// One worker of a Gaggle run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct GaggleWorkerRecord {
    pub id: u32,
    pub name: String,
    /// The users it started over the run.
    pub users: usize,
    /// Where it stood when the record was written.
    pub state: GaggleWorkerState,
    /// When it was lost, RFC 3339, UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lost_at: Option<String>,
    /// Why it was lost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lost_reason: Option<String>,
    /// The sequence number of the last delta merged from it, when lost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seq: Option<u64>,
    /// The metrics deltas the manager refused from it.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub refused_deltas: u64,
    /// Why the last refused delta was refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused_reason: Option<String>,
    /// Why the results leave its metrics out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excluded_reason: Option<String>,
    /// The metrics deltas from it that never arrived.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub missing_deltas: u64,
    /// It finished, after sending metrics, but its final metrics never
    /// arrived: the results hold its last running totals.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub final_missing: bool,
    /// The run's series second it was lost in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lost_second: Option<u64>,
    /// The CPU cores it said its process may use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cores: Option<u32>,
    /// Its highest CPU use over a second, in percent of its cores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_cpu_percent: Option<u32>,
    /// The seconds its CPU use was at or above the saturation threshold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saturated_secs: Option<u64>,
    /// The longest it went without a delta merged while running, in
    /// seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longest_delta_gap_secs: Option<f64>,
    /// How long it ran its share, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_secs: Option<f64>,
    /// Its requests over the run, every request name together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failures: Option<u64>,
    /// Its response times over the run, every request name together, in
    /// milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p50_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p95_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p99_ms: Option<f64>,
    /// Its requests per second over its running time since its metrics
    /// were last reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests_per_second: Option<f64>,
    /// Its requests per second for each of its users.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests_per_user_per_second: Option<f64>,
    /// How far its requests per user per second were from the median of the
    /// running workers, in percent, signed, when there were enough to judge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_vs_median_percent: Option<i32>,
    /// How far its p95 was from the median of the running workers' p95, in
    /// percent, signed, when there were enough to judge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p95_vs_median_percent: Option<i32>,
    /// Why its figures may not be what they seem, most severe first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flags: Vec<GaggleWorkerFlag>,
}

impl GaggleWorkerRecord {
    /// Why the results undercount this worker, other than its loss.
    fn shortfall(&self) -> Vec<String> {
        let mut why = Vec::new();
        if let Some(reason) = &self.excluded_reason {
            why.push(format!("its metrics are left out: {reason}"));
        }
        if self.refused_deltas > 0 {
            why.push(format!(
                "{} of its metrics deltas were refused, the last for {}",
                self.refused_deltas,
                self.refused_reason.as_deref().unwrap_or("no reason given")
            ));
        }
        if self.missing_deltas > 0 {
            why.push(format!(
                "{} of its metrics deltas never arrived",
                self.missing_deltas
            ));
        }
        if self.final_missing {
            why.push("its final metrics never arrived".to_string());
        }
        why
    }

    /// Whether the results undercount this worker.
    #[cfg(feature = "gaggle")]
    pub(crate) fn degraded(&self) -> bool {
        self.state == GaggleWorkerState::Lost || !self.shortfall().is_empty()
    }
}

/// A log left on a worker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GaggleLogLeft {
    pub worker: String,
    /// Where the worker wrote it, when the worker said.
    pub path: String,
}

impl GaggleRecord {
    /// The sentences a degraded run's reports open with.
    pub(crate) fn intro(&self) -> Vec<String> {
        let mut intro = self.degraded_sentences();
        intro.extend(check_sentences(&self.workers));
        if !self.logs_left.is_empty() {
            let left: Vec<String> = self
                .logs_left
                .iter()
                .map(|left| format!("{} on {}", left.path, left.worker))
                .collect();
            intro.push(format!("Logs left on their workers: {}.", left.join("; ")));
        }
        intro
    }

    /// The "Degraded:" sentences of [`Self::intro`]: which workers were lost,
    /// and which the results leave metrics out of. The dashboard says these
    /// too.
    pub(crate) fn degraded_sentences(&self) -> Vec<String> {
        self.degraded_naming(usize::MAX)
    }

    /// [`Self::degraded_sentences`] naming at most [`CHECK_NAMES`] workers
    /// in each, the rest counted, as the dashboard sends them every second.
    #[cfg(feature = "gaggle")]
    pub(crate) fn degraded_sentences_named(&self) -> Vec<String> {
        self.degraded_naming(CHECK_NAMES)
    }

    /// The "Degraded:" sentences, each naming at most `most` workers.
    fn degraded_naming(&self, most: usize) -> Vec<String> {
        let list = |items: &[String]| -> String {
            match items.len() > most {
                true => named(items),
                false => items.join(", "),
            }
        };
        let mut intro = Vec::new();
        let lost: Vec<String> = self
            .workers
            .iter()
            .filter(|worker| worker.state == GaggleWorkerState::Lost)
            .map(|worker| match &worker.lost_reason {
                Some(reason) => format!("{} ({reason})", worker.name),
                None => worker.name.clone(),
            })
            .collect();
        let short: Vec<String> = self
            .workers
            .iter()
            .filter_map(|worker| {
                let why = worker.shortfall();
                (!why.is_empty()).then(|| format!("{} ({})", worker.name, why.join("; ")))
            })
            .collect();
        if self.degraded && !lost.is_empty() {
            intro.push(format!(
                "Degraded: {} of the {} Gaggle workers were lost during the run: {}. The results hold what each sent before it was lost.",
                lost.len(),
                self.workers.len(),
                list(&lost)
            ));
        }
        if self.degraded && !short.is_empty() {
            intro.push(format!(
                "Degraded: the results leave out metrics from {} of the {} Gaggle workers: {}.",
                short.len(),
                self.workers.len(),
                list(&short)
            ));
        }
        intro
    }
}

impl GaggleRecord {
    /// The most events a record keeps: older ones are counted in
    /// `events_dropped`.
    #[cfg(feature = "gaggle")]
    pub(crate) const MAX_EVENTS: usize = 1_000;
}

/// The most workers a "Check:" sentence names; the rest are counted.
const CHECK_NAMES: usize = 10;

/// `items`, at most [`CHECK_NAMES`] of them, joined with commas, the rest
/// counted: `a, b and 3 more`.
pub(crate) fn named(items: &[String]) -> String {
    let shown = &items[..items.len().min(CHECK_NAMES)];
    let mut text = shown.join(", ");
    if items.len() > shown.len() {
        text.push_str(&format!(" and {} more", items.len() - shown.len()));
    }
    text
}

/// Seconds as a report shows them: one decimal, none when it is 0.
pub(crate) fn secs_text(secs: f64) -> String {
    let rounded = (secs * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 {
        format!("{rounded:.0}")
    } else {
        format!("{rounded:.1}")
    }
}

/// `percent` from the median as words: `35% above` or `35% below`.
fn from_median(percent: i32) -> String {
    match percent >= 0 {
        true => format!("{percent}% above"),
        false => format!("{}% below", percent.unsigned_abs()),
    }
}

/// A worker's peak CPU, as a saturated sentence gives it: ` (peak 97% of 4
/// cores)`, or nothing when it did not say.
fn peak_cpu(worker: &GaggleWorkerRecord) -> String {
    match (worker.peak_cpu_percent, worker.cores) {
        (Some(peak), Some(1)) => format!(" (peak {peak}% of 1 core)"),
        (Some(peak), Some(cores)) => format!(" (peak {peak}% of {cores} cores)"),
        (Some(peak), None) => format!(" (peak {peak}%)"),
        (None, _) => String::new(),
    }
}

/// The "Check:" sentences of a Gaggle run: one for each kind of flag a
/// worker's own limits may have shaped the numbers by (CPU saturated,
/// metrics late, rate or p95 far from the other workers'), naming the
/// workers that carry it, in the order given. The reports' intro and the
/// dashboard's banner both say these.
pub(crate) fn check_sentences(workers: &[GaggleWorkerRecord]) -> Vec<String> {
    let flagged = |flag: GaggleWorkerFlag| -> Vec<&GaggleWorkerRecord> {
        workers
            .iter()
            .filter(|worker| worker.flags.contains(&flag))
            .collect()
    };
    let mut sentences = Vec::new();
    let saturated = flagged(GaggleWorkerFlag::Saturated);
    match saturated.as_slice() {
        [] => {}
        [worker] => sentences.push(format!(
            "Check: {} was CPU saturated for {} s in total{}; its share of requests may be capped and its response times inflated by the generator, not the target.",
            worker.name,
            worker.saturated_secs.unwrap_or(0),
            peak_cpu(worker)
        )),
        many => {
            let items: Vec<String> = many
                .iter()
                .map(|worker| {
                    format!(
                        "{} for {} s{}",
                        worker.name,
                        worker.saturated_secs.unwrap_or(0),
                        peak_cpu(worker)
                    )
                })
                .collect();
            sentences.push(format!(
                "Check: {} workers were CPU saturated: {}; their shares of requests may be capped and their response times inflated by the generator, not the target.",
                many.len(),
                named(&items)
            ));
        }
    }
    let gap = |worker: &GaggleWorkerRecord| {
        worker
            .longest_delta_gap_secs
            .map_or_else(String::new, |gap| {
                format!(" (longest gap {} s)", secs_text(gap))
            })
    };
    let lagging = flagged(GaggleWorkerFlag::Lagging);
    match lagging.as_slice() {
        [] => {}
        [worker] => sentences.push(format!(
            "Check: {}'s metrics arrived late{}.",
            worker.name,
            gap(worker)
        )),
        many => {
            let items: Vec<String> = many
                .iter()
                .map(|worker| format!("{}{}", worker.name, gap(worker)))
                .collect();
            sentences.push(format!(
                "Check: the metrics of {} workers arrived late: {}.",
                many.len(),
                named(&items)
            ));
        }
    }
    let outliers = flagged(GaggleWorkerFlag::Outlier);
    for (what, percent) in [
        (
            "p95",
            (|worker: &GaggleWorkerRecord| worker.p95_vs_median_percent)
                as fn(&GaggleWorkerRecord) -> Option<i32>,
        ),
        (
            "requests per user per second",
            |worker: &GaggleWorkerRecord| worker.rate_vs_median_percent,
        ),
    ] {
        let far: Vec<(&GaggleWorkerRecord, i32)> = outliers
            .iter()
            .filter_map(|worker| percent(worker).map(|percent| (*worker, percent)))
            .collect();
        let verb = if what == "p95" { "was" } else { "were" };
        match far.as_slice() {
            [] => {}
            [(worker, percent)] => sentences.push(format!(
                "Check: {}'s {what} {verb} {} the median of the running workers.",
                worker.name,
                from_median(*percent)
            )),
            many => {
                let items: Vec<String> = many
                    .iter()
                    .map(|(worker, percent)| format!("{} ({})", worker.name, from_median(*percent)))
                    .collect();
                sentences.push(format!(
                    "Check: the {what} of {} workers was far from the median of the running workers: {}.",
                    many.len(),
                    named(&items)
                ));
            }
        }
    }
    sentences
}

/// Where a report's graphs start when they do not cover the whole run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GraphsStart {
    /// RFC 3339, UTC.
    pub time: String,
    pub reason: String,
}

impl GraphsStart {
    /// The sentence a report shows.
    pub(crate) fn describe(&self) -> String {
        let time = str::parse::<jiff::Timestamp>(&self.time)
            .map(|time| {
                time.to_zoned_datetime(crate::util::local_zone())
                    .strftime("%Y-%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_else(|_| self.time.clone());
        format!(
            "The graphs start at {time}, not at the start of the run: {}",
            self.reason
        )
    }
}

impl RunRecord {
    /// The paragraphs the HTML and Markdown reports open with: the notes, and
    /// whether the report was written while the run continued.
    pub(crate) fn intro(&self) -> Vec<String> {
        let mut intro = Vec::new();
        if let Some(notes) = self.notes.as_deref().filter(|notes| !notes.is_empty()) {
            intro.push(notes.to_string());
        }
        if self.in_progress {
            intro.push(IN_PROGRESS.to_string());
        }
        if let Some(gaggle) = &self.gaggle {
            intro.extend(gaggle.intro());
        }
        intro
    }
}

/// What a report written by Save report now says.
pub(crate) const IN_PROGRESS: &str =
    "This report was saved while the run was in progress. The report written when the run ends replaces it.";

/// `name` without a trailing `.gz`, and whether it had one: a report or log
/// named `.gz` is written gzipped, in the format the rest of the name gives.
pub(crate) fn without_gz(name: &str) -> (&str, bool) {
    match name.strip_suffix(".gz") {
        Some(inner) => (inner, true),
        None => (name, false),
    }
}

/// The file name of a log in a run's folder: `name` with its format's
/// extension.
pub(crate) fn log_file_name(name: &str, format: Option<&GooseLogFormat>) -> String {
    let extension = match format {
        Some(GooseLogFormat::Csv) => "csv",
        Some(GooseLogFormat::Raw | GooseLogFormat::Pretty) => "log",
        Some(GooseLogFormat::Json) | None => "json",
    };
    format!("{name}.{extension}")
}

/// The folder run folders go in: the one `--output-dir` sits in, or
/// `goose-runs`.
pub(crate) fn parent_folder(configuration: &GooseConfiguration) -> PathBuf {
    match configuration.output_dir() {
        Some(dir) => match Path::new(dir).parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        },
        None => PathBuf::from(DEFAULT_PARENT),
    }
}

/// A run's folder, chosen when the run starts.
#[derive(Clone, Debug)]
pub(crate) struct RunFolder {
    /// The folder, as given or as Goose named it, never made absolute.
    pub path: PathBuf,
}

impl RunFolder {
    /// The folder of a run started at `started`: `--output-dir`, or
    /// `goose-runs/<YYYYMMDD-HHMMSS>`, or the first of `-2`, `-3` and so on
    /// that Goose can take. The folder is created and holds [`RESERVED`]
    /// when this returns.
    pub(crate) fn choose(
        configuration: &GooseConfiguration,
        started: &jiff::ZonedDateTime,
    ) -> io::Result<RunFolder> {
        Ok(RunFolder {
            path: reserve(&Self::base(configuration, started))?,
        })
    }

    /// The name a run started at `started` asks for, before any suffix.
    fn base(configuration: &GooseConfiguration, started: &jiff::ZonedDateTime) -> PathBuf {
        match configuration.output_dir() {
            Some(dir) => PathBuf::from(dir),
            None => Path::new(DEFAULT_PARENT).join(started.strftime("%Y%m%d-%H%M%S").to_string()),
        }
    }

    /// `name` in this folder.
    pub(crate) fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// The folder's name as the dashboard shows it.
    #[cfg(test)]
    pub(crate) fn name(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// The error for a folder Goose can't write to.
    pub(crate) fn error(&self, e: io::Error) -> GooseError {
        folder_error(&self.path, e)
    }

    /// Fail before any load when the folder can't be written to: the nearest
    /// folder that exists must be a folder Goose can create a file in. The
    /// file is removed at once.
    pub(crate) fn check_writable(&self) -> Result<(), GooseError> {
        let mut dir = self.path.as_path();
        loop {
            match std::fs::metadata(dir) {
                Ok(metadata) if metadata.is_dir() => break,
                Ok(_) => {
                    return Err(self.error(io::Error::other(format!(
                        "{} is not a folder",
                        dir.display()
                    ))))
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    dir = match dir.parent() {
                        Some(parent) if !parent.as_os_str().is_empty() => parent,
                        _ => Path::new("."),
                    };
                }
                Err(e) => return Err(self.error(e)),
            }
        }
        let probe = dir.join(format!(".goose-write-check-{}", std::process::id()));
        // A probe left by an earlier process with the same id goes first.
        let _ = std::fs::remove_file(&probe);
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
            .and_then(|_| std::fs::remove_file(&probe))
            .map_err(|e| self.error(e))
    }
}

/// The error for `path` in a run's folder, or the folder, that Goose can't
/// write to.
pub(crate) fn folder_error(path: &Path, e: io::Error) -> GooseError {
    GooseError::InvalidOption {
        option: "--output-dir".to_string(),
        value: path.to_string_lossy().into_owned(),
        detail: format!("Can't write to {}: {e}", path.display()),
    }
}

/// Take `base`, or the first of `base-2`, `base-3` and so on, that is
/// missing or an empty folder: create it, then create [`RESERVED`] in it only
/// if no other process has, so two processes never take the same folder.
fn reserve(base: &Path) -> io::Result<PathBuf> {
    if let Some(parent) = base
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let name = base
        .file_name()
        .map(|name| name.to_string_lossy().into_owned());
    let mut n = 1u32;
    // Another process can remove an empty folder between the steps below;
    // the same name is then tried again, a few times at most.
    let mut retries = 3;
    loop {
        let candidate = match (n, &name) {
            (1, _) | (_, None) => base.to_path_buf(),
            (n, Some(name)) => base.with_file_name(format!("{name}-{n}")),
        };
        let (created, free) = match std::fs::create_dir(&candidate) {
            Ok(()) => (true, Ok(true)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                (false, is_empty_folder(&candidate))
            }
            Err(e) => return Err(e),
        };
        let taken = match free {
            Ok(true) => std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(candidate.join(RESERVED))
                .map(|_| true),
            other => other,
        };
        match taken {
            Ok(true) => return Ok(candidate),
            Ok(false) => {}
            // Another process took it first.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound && retries > 0 => {
                retries -= 1;
                continue;
            }
            Err(e) => {
                if created {
                    let _ = std::fs::remove_dir(&candidate);
                }
                return Err(e);
            }
        }
        if name.is_none() {
            break;
        }
        n += 1;
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("{} already holds files", base.display()),
    ))
}

/// True when `path` is a folder with nothing in it, never following a
/// symlink.
fn is_empty_folder(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(std::fs::read_dir(path)?.next().is_none()),
        Ok(_) => Ok(false),
        Err(e) => Err(e),
    }
}

/// What Goose writes for each run, kept on [`GooseAttack`].
#[derive(Debug, Default)]
pub(crate) struct Output {
    /// The run's folder, chosen when the run starts, when it may need one.
    pub folder: Option<RunFolder>,
    /// The folder this process reserves with [`RESERVED`]. It stays reserved
    /// until its run ends. While a bare `--goose-log` is open there, it stays
    /// reserved until the next run starts.
    reserved: Option<PathBuf>,
    /// Save report: write `report.json` and `report.html` into the folder.
    pub save_report: bool,
    /// Goose turned Save report off for this run, as the folder only the
    /// dashboard asked for can't be written to; it is on again when the run
    /// ends.
    save_report_held: bool,
    /// Include graph data in the JSON report.
    pub graph_data: bool,
    /// When the run started.
    pub started: Option<jiff::Timestamp>,
    /// The folder of the last report written into a run's folder at the end
    /// of a run.
    pub last_report: Option<String>,
    /// Why the last report Goose tried to write into the folder failed,
    /// shared with the task Save report now writes in.
    error: Arc<Mutex<Option<String>>>,
    /// The reports Goose has written into a run's folder in this process,
    /// shared with the task Save report now writes in.
    writes: Arc<AtomicU64>,
    /// Save report now wrote a report during this run, which the report at
    /// its end replaces.
    pub saved_now: bool,
    /// The report Save report now is writing.
    pub saving_now: Option<tokio::task::JoinHandle<()>>,
}

impl Output {
    /// Why the last report Goose tried to write into the folder failed.
    #[cfg(any(test, feature = "dashboard"))]
    pub(crate) fn error(&self) -> Option<String> {
        lock(&self.error).clone()
    }

    pub(crate) fn set_error(&self, error: Option<String>) {
        *lock(&self.error) = error;
    }

    /// Why the run in progress has no folder.
    #[cfg(feature = "dashboard")]
    fn no_folder_reason(&self) -> String {
        self.error()
            .unwrap_or_else(|| "this run has no folder".to_string())
    }

    /// As a run ends: turn Save report on again if Goose turned it off for
    /// the run, as its folder could not be written to.
    pub(crate) fn end_save_report_hold(&mut self) {
        if std::mem::take(&mut self.save_report_held) {
            self.save_report = true;
        }
    }

    /// Give up the run's folder: remove [`RESERVED`], then the folder if that
    /// leaves it empty. Only the first call does anything.
    pub(crate) fn release_folder(&mut self) {
        release(self.reserved.take());
    }
}

/// Remove [`RESERVED`] from `folder`, then the folder if that leaves it empty.
fn release(folder: Option<PathBuf>) {
    if let Some(folder) = folder {
        let _ = std::fs::remove_file(folder.join(RESERVED));
        let _ = std::fs::remove_dir(&folder);
    }
}

/// `mutex` locked, even after a panic while it was held.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Drop for Output {
    /// A run that ends with an error still gives up its folder.
    fn drop(&mut self) {
        self.release_folder();
    }
}

/// The seconds of graph data Goose keeps for the dashboard while no report
/// at the end of the run needs more: twice its chart window.
pub(crate) const DASHBOARD_GRAPH_SECS: usize =
    crate::metrics::dashboard_snapshot::SERIES_WINDOW_SECS as usize * 2;

impl GooseAttack {
    /// Record how the run ended. The first cause recorded wins.
    pub(crate) fn set_ended_by(&mut self, ended_by: EndedBy, reason: Option<String>) {
        if self.run_in_progress && self.ended_by.is_none() {
            self.ended_by = Some((ended_by, reason));
        }
    }

    /// Whether the graph data is kept for the whole run: a report will be
    /// written at its end, to a `--report-file` path or by Save report.
    pub(crate) fn keeps_full_graph(&self) -> bool {
        self.configuration.keeps_full_graph(self.output.save_report)
    }

    /// Whether the per second histograms also fold into whole run columns,
    /// for the report's response time heatmap, the JSON report's
    /// percentiles over time and the dashboard's whole run view: whenever
    /// the histograms are kept, with or without a report. The column
    /// budgets bound them however long the run.
    pub(crate) fn records_latency_columns(&self) -> bool {
        self.configuration.records_latency_series()
    }

    /// When a run starts: choose its folder when it may need one, failing
    /// before any load when it can't be written to. A folder only the
    /// dashboard asks for that can't be written to is skipped with a warning
    /// instead, and Save report is off for the run.
    pub(crate) fn start_run_folder(&mut self) -> Result<(), GooseError> {
        // The last run's folder is given up only once a bare --goose-log has
        // moved out of it, so no other process deletes the open log.
        let previous = self.output.reserved.take();
        let started = self.choose_run_folder();
        release(previous);
        started
    }

    /// Whether a bare `--goose-log` is open in the run's folder, and stays
    /// open there after the run ends until the next run starts.
    pub(crate) fn goose_log_in_folder(&self) -> bool {
        self.configuration.goose_log() == Some(RUN_FOLDER) && crate::logger::goose_log_installed()
    }

    /// [`Self::start_run_folder`], before the last run's folder is given up.
    fn choose_run_folder(&mut self) -> Result<(), GooseError> {
        self.output.folder = None;
        self.output.last_report = None;
        self.output.set_error(None);
        self.output.saved_now = false;
        self.output.started = None;
        self.output.end_save_report_hold();
        if !self.configuration.uses_run_folder() {
            return Ok(());
        }
        let started = jiff::Timestamp::now().to_zoned_datetime(crate::util::local_zone());
        let folder = RunFolder::choose(&self.configuration, &started)
            .map_err(|e| folder_error(&RunFolder::base(&self.configuration, &started), e))
            .and_then(|folder| {
                self.output.reserved = Some(folder.path.clone());
                folder.check_writable().map(|()| folder)
            });
        let folder = match folder {
            Ok(folder) => folder,
            Err(e) if self.configuration.folder_only_for_dashboard() => {
                let reason = reason(&e);
                warn!("{reason}. This run's report is not saved.");
                self.output.release_folder();
                self.output.set_error(Some(reason));
                if self.output.save_report {
                    self.output.save_report = false;
                    self.output.save_report_held = true;
                }
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        // A bare --goose-log moves to each run's folder as the run starts.
        if self.configuration.goose_log() == Some(RUN_FOLDER) {
            let name = match self.configuration.compress {
                Some(_) => format!("{GOOSE_LOG}.gz"),
                None => GOOSE_LOG.to_string(),
            };
            // Move the log first, so the line naming this run's folder lands
            // in that folder's log. A failure here ends the session, so the
            // last run's folder, given up next, holds no open log after it.
            move_goose_log(&folder.file(&name)).map_err(|e| folder.error(e))?;
        }
        info!("writing this run's files to {}", folder.path.display());
        self.output.folder = Some(folder);
        Ok(())
    }

    /// The record of a report drawn from `graph_data`, whose first second is
    /// where its graphs start.
    pub(crate) fn report_record_for(&self, in_progress: bool, graph_data: &GraphData) -> RunRecord {
        self.report_record(in_progress, graph_data.first_second())
    }

    /// The record of the run in its reports: written while it continues when
    /// `in_progress`, otherwise at its end. `graphs_from` is the first second
    /// of the run the graph data holds.
    pub(crate) fn report_record(&self, in_progress: bool, graphs_from: usize) -> RunRecord {
        let (ended_by, canceled_reason) = match (in_progress, &self.ended_by) {
            (true, _) => (None, None),
            (false, Some((ended_by, reason))) => (Some(*ended_by), reason.clone()),
            (false, None) => (Some(EndedBy::Completed), None),
        };
        RunRecord {
            notes: self.configuration.notes().map(str::to_string),
            goose_version: env!("CARGO_PKG_VERSION").to_string(),
            test: test_name(),
            started: self.output.started.map(rfc3339),
            ended: (!in_progress).then(|| rfc3339(jiff::Timestamp::now())),
            ended_by,
            canceled_reason,
            in_progress,
            graphs_start: self.graphs_start(graphs_from),
            gaggle: self.gaggle_record(),
        }
    }

    /// The Gaggle section of the run record: a manager's workers.
    fn gaggle_record(&self) -> Option<GaggleRecord> {
        #[cfg(feature = "gaggle")]
        {
            self.gaggle_run_record()
        }
        #[cfg(not(feature = "gaggle"))]
        None
    }

    /// Where the graphs start when they do not cover the whole run, as the
    /// dashboard keeps only its window while no report needs more.
    fn graphs_start(&self, graphs_from: usize) -> Option<GraphsStart> {
        let started = self.output.started.filter(|_| graphs_from > 0)?;
        let reason = if self.keeps_full_graph() {
            format!(
                "Save report was off for part of the run, and Goose then keeps only the dashboard's last {} minutes of graphs.",
                DASHBOARD_GRAPH_SECS / 60
            )
        } else {
            format!(
                "Save report is off, so Goose keeps only the dashboard's last {} minutes of graphs.",
                DASHBOARD_GRAPH_SECS / 60
            )
        };
        Some(GraphsStart {
            time: rfc3339(started + jiff::SignedDuration::from_secs(graphs_from as i64)),
            reason,
        })
    }

    /// When a run has fully stopped: write the `--report-file` reports and, with
    /// Save report on or after a Save report now, the folder's, attempting
    /// both even if one fails. Returns the first error. When the session
    /// `returns_to_idle`, a folder's report that fails is only logged and
    /// shown on the dashboard, and the session goes on. When the session shuts
    /// down after the run instead, as after an autostarted run that ends on its
    /// own, a Controller `shutdown` or Ctrl-C, it returns that error.
    pub(crate) async fn write_end_of_run(
        &mut self,
        returns_to_idle: bool,
    ) -> Result<(), GooseError> {
        // A report Save report now is still writing finishes first, so this
        // one replaces it.
        if let Some(saving) = self.output.saving_now.take() {
            let _ = saving.await;
        }
        // Load the baseline once for all report writers. A baseline that no
        // longer loads fails the --report-file reports, as it does at
        // startup, and the folder's report is written without it.
        let (baseline, baseline_error) = match &self.configuration.baseline_file {
            Some(file) => match load_baseline_file(file) {
                Ok(baseline) => (Some(baseline), None),
                Err(e) => (None, Some(e)),
            },
            None => (None, None),
        };
        let record = self.report_record_for(false, &self.graph_data);
        let save = self.output.save_report || self.output.saved_now;
        let folder = match (save, self.output.folder.as_ref()) {
            (true, Some(folder)) => Some(folder.path.clone()),
            _ => None,
        };
        // The HTML report is generated once for --report-file and the folder.
        let mut html = None;
        let source = self.report_source(&record);
        let report_files = match baseline_error {
            Some(e) => Err(e),
            None => {
                self.write_report_files(&source, baseline.as_ref(), &mut html)
                    .await
            }
        };
        let written = match folder {
            None => return report_files,
            Some(folder) => write_folder_report(
                &folder,
                &source,
                baseline.as_ref(),
                &mut html,
                self.configuration.compress,
            )
            .map(|files| (folder, files)),
        };
        match written {
            Ok((folder, files)) => {
                for file in files {
                    info!("report file written to: {}", file.display());
                }
                self.output.last_report = Some(folder.to_string_lossy().into_owned());
                self.output.set_error(None);
                self.output.writes.fetch_add(1, Ordering::Relaxed);
                // Listing reads every saved report, so it runs off the async
                // runtime. The run just saved stays reserved until it ends.
                if let Some(keep) = self.configuration.keep_runs.filter(|keep| *keep > 0) {
                    let parent = parent_folder(&self.configuration);
                    if let Err(e) =
                        tokio::task::spawn_blocking(move || prune_saved_runs(&parent, keep)).await
                    {
                        warn!("[runs]: can't prune saved runs: {e}");
                    }
                }
                report_files
            }
            Err(e) => {
                let reason = reason(&e);
                error!("couldn't save the report: {reason}");
                self.output.set_error(Some(reason));
                if returns_to_idle {
                    report_files
                } else {
                    report_files.and(Err(e))
                }
            }
        }
    }
}

impl GooseAttack {
    /// `--render-report`: write the reports `--report-file` paths name from the
    /// JSON report at `path`, without running a load test.
    pub(crate) async fn render_report(&self, path: &str) -> Result<GooseMetrics, GooseError> {
        let loaded =
            LoadedReport::read(Path::new(path)).map_err(|detail| GooseError::InvalidOption {
                option: "--render-report".to_string(),
                value: path.to_string(),
                detail,
            })?;
        let baseline = match &self.configuration.baseline_file {
            Some(file) => Some(load_baseline_file(file)?),
            None => None,
        };
        let empty = GraphData::new();
        let source = loaded.source(&self.configuration, &empty);
        self.create_reports().await?;
        self.write_report_files(&source, baseline.as_ref(), &mut None)
            .await?;
        Ok(loaded.data.raw_metrics.into_owned())
    }

    /// The report this run writes, as the dashboard shows it.
    #[cfg(feature = "dashboard")]
    pub(crate) fn report_snapshot(&self) -> SnapshotReport {
        SnapshotReport {
            save: self.output.save_report,
            graph_data: self.output.graph_data,
            folder: self
                .output
                .folder
                .as_ref()
                .map(|folder| folder.path.to_string_lossy().into_owned()),
            paths: self.configuration.report_paths(),
            notes: self.configuration.notes().map(str::to_string),
            last_report: self.output.last_report.clone(),
            last_report_name: self
                .output
                .last_report
                .as_deref()
                .and_then(|folder| Path::new(folder).file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .filter(|name| is_report_name(name)),
            error: self.output.error(),
            writes: self.output.writes.load(Ordering::Relaxed),
        }
    }
}

/// One report the runs panel lists: a folder's name and what its
/// `report.json` says about its run.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct ListedReport {
    /// The folder's name, which the report routes take.
    pub name: String,
    #[serde(flatten)]
    pub record: RunRecord,
    /// Still marked in progress, and the folder of the run in progress now.
    pub running: bool,
    pub duration_secs: u64,
    pub max_users: u64,
    pub requests: u64,
    pub failed_requests: u64,
    /// When the run started, else when the report was written: what the list
    /// is sorted by. Seconds since the epoch.
    #[serde(skip)]
    sort_key: i64,
}

/// What a listing remembers of each `report.json`, by path, so a file is
/// parsed again only when its size or modification time changes.
pub(crate) type ListingCache = HashMap<PathBuf, (u64, std::time::SystemTime, ListedReport)>;

/// True for a folder name the report routes take: a letter or digit, then
/// letters, digits, `.`, `_` and `-`. Never `..`, never a path.
pub(crate) fn is_report_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The real folder `name` in `parent` and the regular `report.json`, else
/// `report.json.gz`, in it, never following a symlink.
pub(crate) fn report_folder(parent: &Path, name: &str) -> Option<(PathBuf, PathBuf)> {
    if !is_report_name(name) {
        return None;
    }
    let folder = parent.join(name);
    if !std::fs::symlink_metadata(&folder).is_ok_and(|m| m.file_type().is_dir()) {
        return None;
    }
    let json = regular_file(&folder, REPORT_JSON)?;
    Some((folder, json))
}

/// The regular file `name`, else `name.gz`, in `folder`, never following a
/// symlink.
pub(crate) fn regular_file(folder: &Path, name: &str) -> Option<PathBuf> {
    [name.to_string(), format!("{name}.gz")]
        .iter()
        .map(|name| folder.join(name))
        .find(|path| std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file()))
}

/// The reports in the folders of `parent`, one level down, newest first.
/// `running` is the folder of the run in progress, if any. A folder that
/// does not exist lists nothing; a report that can't be read is left out.
pub(crate) fn list_reports(
    parent: &Path,
    running: Option<&Path>,
    cache: &mut ListingCache,
) -> io::Result<Vec<ListedReport>> {
    let entries = match std::fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            cache.clear();
            return Ok(Vec::new());
        }
        Err(e) => return Err(e),
    };
    let mut listed = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for entry in entries.filter_map(Result::ok) {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Some((folder, json)) = report_folder(parent, &name) else {
            continue;
        };
        let Ok(metadata) = std::fs::metadata(&json) else {
            continue;
        };
        let modified = metadata.modified().unwrap_or(std::time::UNIX_EPOCH);
        seen.insert(json.clone());
        let cached = cache
            .get(&json)
            .filter(|(len, time, _)| *len == metadata.len() && *time == modified)
            .map(|(_, _, report)| report.clone());
        let mut report = match cached {
            Some(report) => report,
            None => match read_listed(&json, &name, modified) {
                Some(report) => {
                    cache.insert(json.clone(), (metadata.len(), modified, report.clone()));
                    report
                }
                None => continue,
            },
        };
        report.running = report.record.in_progress && running == Some(folder.as_path());
        listed.push(report);
    }
    cache.retain(|path, _| seen.contains(path));
    listed.sort_by(|a, b| {
        b.sort_key
            .cmp(&a.sort_key)
            .then_with(|| b.name.cmp(&a.name))
    });
    Ok(listed)
}

/// The record of the run in the JSON report at `json`, plain or gzipped.
pub(crate) fn read_record(json: &Path) -> Option<RunRecord> {
    let text = read_stored_text(json).ok()?;
    serde_json::from_str(&text).ok()
}

/// Whether the runs panel would list the report at `json`: Delete touches
/// nothing in a folder the panel does not show.
#[cfg(feature = "dashboard")]
pub(crate) fn is_listed(json: &Path) -> bool {
    read_listed(json, "", std::time::UNIX_EPOCH).is_some()
}

/// What the runs panel shows of the report at `json`, in the folder `name`.
fn read_listed(json: &Path, name: &str, modified: std::time::SystemTime) -> Option<ListedReport> {
    #[derive(Deserialize)]
    struct Listed {
        raw_metrics: Metrics,
    }
    #[derive(Deserialize)]
    struct Metrics {
        #[serde(default)]
        duration: u64,
        #[serde(default)]
        maximum_users: u64,
        #[serde(default)]
        requests: HashMap<String, Requests>,
    }
    #[derive(Deserialize)]
    struct Requests {
        #[serde(default)]
        success_count: u64,
        #[serde(default)]
        fail_count: u64,
    }
    let text = read_stored_text(json).ok()?;
    let record: RunRecord = serde_json::from_str(&text).ok()?;
    let metrics = serde_json::from_str::<Listed>(&text).ok()?.raw_metrics;
    // The file's mtime is needed only when `started` is missing or does not
    // parse, and only then can an mtime out of jiff's range drop the run.
    let sort_key = match record
        .started
        .as_deref()
        .and_then(|started| str::parse::<jiff::Timestamp>(started).ok())
    {
        Some(started) => started.as_second(),
        None => jiff::Timestamp::try_from(modified).ok()?.as_second(),
    };
    Some(ListedReport {
        name: name.to_string(),
        record,
        running: false,
        duration_secs: metrics.duration,
        max_users: metrics.maximum_users,
        // A report's counts are whatever its file says, and a Gaggle
        // manager's are every worker's added up: the totals saturate.
        requests: metrics
            .requests
            .values()
            .map(|r| r.success_count.saturating_add(r.fail_count))
            .fold(0, u64::saturating_add),
        failed_requests: metrics
            .requests
            .values()
            .map(|r| r.fail_count)
            .fold(0, u64::saturating_add),
        sort_key,
    })
}

/// The name of a folder Goose is writing to, shared by the main loop, the
/// dashboard's report routes and the Controllers.
#[derive(Clone, Debug, Default)]
pub(crate) struct RunningFolder(Arc<Mutex<Option<String>>>);

impl RunningFolder {
    /// Set the folder, or `None` once Goose no longer writes to it.
    pub(crate) fn set(&self, folder: Option<&Path>) {
        let name = folder
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned());
        *lock(&self.0) = name;
    }

    /// The folder's name, if Goose is writing to one.
    pub(crate) fn get(&self) -> Option<String> {
        lock(&self.0).clone()
    }

    /// Whether this is the folder `name`, at `folder` in `parent`: by name, or
    /// by identity, so a name in another case on a filesystem that ignores
    /// case is still this folder.
    #[cfg(feature = "dashboard")]
    pub(crate) fn is(&self, parent: &Path, name: &str, folder: &Path) -> bool {
        self.get().is_some_and(|own| {
            own == name
                || std::fs::symlink_metadata(parent.join(&own))
                    .is_ok_and(|metadata| same_file(folder, &metadata))
        })
    }
}

/// True when the open file's metadata is that of the file at `path` now, by
/// device and inode where the platform has them.
pub(crate) fn same_file(path: &Path, opened: &std::fs::Metadata) -> bool {
    let Ok(at_path) = std::fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        at_path.dev() == opened.dev() && at_path.ino() == opened.ino()
    }
    #[cfg(not(unix))]
    {
        at_path.file_type().is_file() && at_path.len() == opened.len()
    }
}

/// The file at `path`, opened and checked to be the regular file at the path
/// now, so a symlink swapped in after [`regular_file`] checked the path is
/// never read.
pub(crate) fn open_regular(path: &Path) -> io::Result<std::fs::File> {
    let file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || !same_file(path, &metadata) {
        return Err(io::Error::other("the report changed"));
    }
    Ok(file)
}

/// A report stored in a run's folder, read whole through [`open_regular`],
/// gunzipped when its name ends in `.gz`.
pub(crate) fn read_stored(path: &Path) -> io::Result<Vec<u8>> {
    let file = open_regular(path)?;
    let mut out = Vec::new();
    if without_gz(&path.to_string_lossy()).1 {
        io::Read::read_to_end(&mut flate2::read::MultiGzDecoder::new(file), &mut out)?;
    } else {
        io::Read::read_to_end(&mut io::BufReader::new(file), &mut out)?;
    }
    Ok(out)
}

/// [`read_stored`] as text.
pub(crate) fn read_stored_text(path: &Path) -> io::Result<String> {
    String::from_utf8(read_stored(path)?).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "stream did not contain valid UTF-8",
        )
    })
}

/// How many saved run reads the Controllers run at once. A read holds its
/// permit until it ends, after a timeout too, so reads a client gave up on
/// can not pile up.
pub(crate) const SAVED_RUN_READERS: usize = 2;

/// The saved runs every front end reads: the folder run folders go in, the
/// folder of the run in progress, and the listing cache, all shared, so the
/// dashboard and the Controllers list the same runs alike.
#[derive(Clone, Debug)]
pub(crate) struct SavedRuns {
    /// [`parent_folder`], as given, never made absolute.
    pub parent: PathBuf,
    /// The folder of the run in progress, set by the main loop.
    pub running: RunningFolder,
    /// What the last listing parsed, by path.
    pub cache: Arc<Mutex<ListingCache>>,
    /// The Controllers' reads, at most [`SAVED_RUN_READERS`] at once.
    pub readers: Arc<tokio::sync::Semaphore>,
}

impl SavedRuns {
    /// The saved runs in `configuration`'s [`parent_folder`].
    pub(crate) fn new(configuration: &GooseConfiguration) -> Self {
        SavedRuns {
            parent: parent_folder(configuration),
            running: RunningFolder::default(),
            cache: Arc::new(Mutex::new(ListingCache::new())),
            readers: Arc::new(tokio::sync::Semaphore::new(SAVED_RUN_READERS)),
        }
    }

    /// The reports in [`Self::parent`], newest first, as [`list_reports`]
    /// lists them, the run in progress marked as running.
    pub(crate) fn list(&self) -> io::Result<Vec<ListedReport>> {
        let running = self.running.get().map(|name| self.parent.join(name));
        list_reports(&self.parent, running.as_deref(), &mut lock(&self.cache))
    }
}

/// The HTML report (`ext` "html") or the Markdown report (any other `ext`)
/// rendered from the JSON report at `json`, as the dashboard serves it for a
/// folder that lacks it. An error is one line for the person who asked.
pub(crate) fn render_report(json: &Path, ext: &str) -> Result<Vec<u8>, String> {
    let text = read_stored_text(json).map_err(|e| format!("Can't read {}: {e}", json.display()))?;
    let loaded = LoadedReport::parse(&text).map_err(|e| {
        e.describe(|e| format!("{} is not a Goose JSON report: {e}", json.display()))
    })?;
    let configuration = GooseConfiguration::default();
    let empty = GraphData::new();
    let source = loaded.source(&configuration, &empty);
    let mut out = Vec::new();
    let written = match ext {
        "html" => source.html(None).map(|html| out = html.into_bytes()),
        _ => source.write_markdown(&mut out, None),
    };
    written.map_err(|e| format!("Can't render the report: {e}"))?;
    Ok(out)
}

/// The Markdown report of the run in `folder`, whose JSON report is `json`:
/// its `report.md`, plain or gzipped, else rendered from the JSON report.
/// The same text `GET /api/v1/reports/{name}/report.md` serves.
pub(crate) fn report_markdown(folder: &Path, json: &Path) -> Result<Vec<u8>, String> {
    match regular_file(folder, REPORT_MD) {
        Some(stored) => {
            read_stored(&stored).map_err(|e| format!("Can't read the Markdown report: {e}"))
        }
        None => render_report(json, "md"),
    }
}

/// Run `run_name`, whose JSON report is `newer_json`, compared to the
/// baseline run `baseline_name`, as Markdown: [`compared_runs_line`], a blank
/// line, then the report with the baseline's deltas. The same text
/// `GET /api/v1/reports/{run}/compare.md?baseline={baseline}` serves.
pub(crate) fn compare_markdown(
    newer_json: &Path,
    run_name: &str,
    baseline_json: &Path,
    baseline_name: &str,
) -> Result<Vec<u8>, String> {
    let report =
        crate::metrics::compare_reports(newer_json, run_name, baseline_json, baseline_name)?;
    let mut out =
        compared_runs_line(newer_json, run_name, baseline_json, baseline_name).into_bytes();
    out.extend_from_slice(b"\n\n");
    out.extend(report);
    Ok(out)
}

/// The first line of a comparison: which run is compared to which baseline,
/// with when each started, from their JSON reports.
pub(crate) fn compared_runs_line(
    newer_json: &Path,
    run_name: &str,
    baseline_json: &Path,
    baseline_name: &str,
) -> String {
    let started = |json: &Path| {
        read_record(json)
            .and_then(|record| record.started)
            .and_then(|started| utc_text(&started))
            .unwrap_or_else(|| "at an unknown time".to_string())
    };
    format!(
        "Run {run_name} (started {}) compared to baseline {baseline_name} (started {}).",
        started(newer_json),
        started(baseline_json)
    )
}

/// An RFC 3339 time as `YYYY-MM-DD HH:MM:SS UTC`, or `None` if it is not one.
pub(crate) fn utc_text(time: &str) -> Option<String> {
    str::parse::<jiff::Timestamp>(time)
        .ok()
        .map(|time| time.strftime("%Y-%m-%d %H:%M:%S UTC").to_string())
}

/// The reports and logs Goose removes from a saved run's folder, plain and
/// gzipped.
pub(crate) fn deletable_files() -> Vec<String> {
    let mut names = vec![
        REPORT_JSON.to_string(),
        REPORT_HTML.to_string(),
        REPORT_MD.to_string(),
        GOOSE_LOG.to_string(),
    ];
    for name in LOG_NAMES {
        for extension in ["json", "csv", "log"] {
            names.push(format!("{name}.{extension}"));
        }
    }
    let gzipped: Vec<String> = names.iter().map(|name| format!("{name}.gz")).collect();
    names.extend(gzipped);
    // The reports' temporary files, left by a process that ended while
    // writing one.
    let temporary: Vec<String> = [REPORT_JSON, REPORT_HTML]
        .iter()
        .flat_map(|name| [format!(".{name}.tmp"), format!(".{name}.gz.tmp")])
        .collect();
    names.extend(temporary);
    names
}

/// Whether a Goose process reserves `folder` for its run, so Delete leaves it
/// alone.
/// A process that ended without giving the folder up leaves [`RESERVED`]
/// behind; removing that file by hand frees the folder.
pub(crate) fn is_reserved(folder: &Path) -> bool {
    std::fs::symlink_metadata(folder.join(RESERVED)).is_ok()
}

/// Remove a saved run's reports and Goose logs, then its folder if empty.
/// Unknown files keep the folder in place. Symlinks are removed, never followed.
pub(crate) fn delete_run_files(folder: &Path) -> io::Result<()> {
    for file in deletable_files() {
        let path = folder.join(file);
        if std::fs::symlink_metadata(&path).is_ok_and(|m| !m.is_dir()) {
            std::fs::remove_file(&path)?;
        }
    }
    let _ = std::fs::remove_dir(folder);
    Ok(())
}

/// Delete the runs listed in `parent` past the newest `keep`, logging failures
/// instead of returning them. Reserved folders, including the run just saved,
/// stay.
fn prune_saved_runs(parent: &Path, keep: usize) {
    let listed = match list_reports(parent, None, &mut ListingCache::new()) {
        Ok(listed) => listed,
        Err(e) => {
            warn!("[runs]: can't list saved runs in {}: {e}", parent.display());
            return;
        }
    };
    for report in listed.iter().skip(keep) {
        let folder = parent.join(&report.name);
        if is_reserved(&folder) {
            continue;
        }
        if let Err(e) = delete_run_files(&folder) {
            warn!("[runs]: can't delete saved run {}: {e}", folder.display());
        }
    }
}

#[cfg(feature = "dashboard")]
impl GooseAttack {
    /// The dashboard's Save report and Include graph data switches, which can
    /// change at any time. Turning Save report on during a run keeps the
    /// graphs from then on, and the dashboard's window before it.
    pub(crate) fn control_report(
        &mut self,
        goose_attack_run_state: &mut GooseAttackRunState,
        save: Option<bool>,
        graph_data: Option<bool>,
    ) -> ControlOutcome {
        if save == Some(true) && self.configuration.no_metrics {
            return self.control_outcome(
                goose_attack_run_state,
                false,
                Some("invalid_report"),
                "--no-metrics keeps no report to save",
                None,
            );
        }
        if save == Some(true) && self.run_in_progress && self.output.folder.is_none() {
            let message = self.output.no_folder_reason();
            return self.control_outcome(
                goose_attack_run_state,
                false,
                Some("invalid_report"),
                message,
                None,
            );
        }
        if let Some(graph_data) = graph_data {
            self.output.graph_data = graph_data;
        }
        if save.is_some() {
            self.output.save_report_held = false;
        }
        if let Some(save) = save.filter(|save| *save != self.output.save_report) {
            let keeps_before = self.keeps_full_graph();
            self.output.save_report = save;
            let keep = self.keeps_full_graph();
            if self.run_in_progress && keep != keeps_before {
                let _ = goose_attack_run_state
                    .metrics_cmd_tx
                    .send(MetricsCommand::KeepGraph { keep });
            }
        }
        let message = format!(
            "save report {}, include graph data {}",
            if self.output.save_report { "on" } else { "off" },
            if self.output.graph_data { "on" } else { "off" }
        );
        self.control_outcome(goose_attack_run_state, true, None, message, None)
    }

    /// Save report now: write the run's report into its folder as it stands,
    /// marked in progress, while the run continues. The report at the end of
    /// the run replaces it.
    pub(crate) async fn control_save_report_now(
        &mut self,
        goose_attack_run_state: &mut GooseAttackRunState,
    ) -> Result<ControlOutcome, GooseError> {
        let refuse = |attack: &Self, state: &GooseAttackRunState, error, message: &str| {
            Ok(attack.control_outcome(state, false, Some(error), message.to_string(), None))
        };
        if self.configuration.no_metrics {
            return refuse(
                self,
                goose_attack_run_state,
                "invalid_report",
                "--no-metrics keeps no report to save",
            );
        }
        if !self.run_in_progress {
            return refuse(
                self,
                goose_attack_run_state,
                "invalid_phase",
                "Save report now needs a run in progress",
            );
        }
        let Some(folder) = self.output.folder.clone() else {
            let message = self.output.no_folder_reason();
            return refuse(self, goose_attack_run_state, "report_failed", &message);
        };
        if self
            .output
            .saving_now
            .as_ref()
            .is_some_and(|saving| !saving.is_finished())
        {
            return refuse(
                self,
                goose_attack_run_state,
                "report_busy",
                "a report is being saved; try again when it is written",
            );
        }
        if let Err(e) = folder.check_writable() {
            let reason = reason(&e);
            self.output.set_error(Some(reason.clone()));
            return refuse(self, goose_attack_run_state, "report_failed", &reason);
        }
        self.update_duration();
        let (respond, report_data) = tokio::sync::oneshot::channel();
        let sent = goose_attack_run_state
            .metrics_cmd_tx
            .send(MetricsCommand::GetReportData {
                duration: self.metrics.duration,
                total_users: self.metrics.total_users,
                maximum_users: self.metrics.maximum_users,
                history: self.metrics.history.clone(),
                respond,
            });
        let (Ok(()), Ok((metrics, graph_data))) = (sent, report_data.await) else {
            return refuse(
                self,
                goose_attack_run_state,
                "report_failed",
                "the metrics are not available",
            );
        };
        let folder_path = folder.path.clone();
        let record = self.report_record_for(true, &graph_data);
        let configuration = self.configuration.clone();
        let graph_data_in_json = self.output.graph_data;
        let compress = self.configuration.compress;
        let error = Arc::clone(&self.output.error);
        let writes = Arc::clone(&self.output.writes);
        self.output.saved_now = true;
        self.output.saving_now = Some(tokio::task::spawn_blocking(move || {
            let baseline = match configuration
                .baseline_file
                .as_ref()
                .map(|file| load_baseline_file(file).map_err(|e| (file.clone(), reason(&e))))
            {
                Some(Ok(baseline)) => Some(baseline),
                Some(Err((file, reason))) => {
                    warn!("the report saved now has no baseline, as {file} doesn't load: {reason}");
                    None
                }
                None => None,
            };
            let source = crate::metrics::ReportSource {
                configuration: &configuration,
                metrics: &metrics,
                graph_data: &graph_data,
                graphs: true,
                heatmap: None,
                percentiles: None,
                loaded: None,
                record: &record,
                graph_data_in_json,
            };
            match write_folder_report(
                &folder_path,
                &source,
                baseline.as_ref(),
                &mut None,
                compress,
            ) {
                Ok(files) => {
                    for file in files {
                        info!("in progress report written to: {}", file.display());
                    }
                    *lock(&error) = None;
                    writes.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => {
                    let reason = reason(&e);
                    error!("couldn't save the report now: {reason}");
                    *lock(&error) = Some(reason);
                }
            }
        }));
        let message = format!("saving the report to {}", folder.path.display());
        Ok(self.control_outcome(goose_attack_run_state, true, None, message, None))
    }
}

/// Why `e` happened, as the dashboard shows it: an invalid option's detail,
/// which its `Display` leaves out.
pub(crate) fn reason(e: &GooseError) -> String {
    match e {
        GooseError::InvalidOption { detail, .. } => detail.clone(),
        other => other.to_string(),
    }
}

/// RFC 3339 in UTC, to the second, as the JSON report records times.
pub(crate) fn rfc3339(time: jiff::Timestamp) -> String {
    time.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// The load test's executable name, without extension.
pub(crate) fn test_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "goose-folder-test-{name}-{}-{}",
            std::process::id(),
            jiff::Timestamp::now().as_nanosecond()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn configuration(output_dir: Option<&Path>) -> GooseConfiguration {
        GooseConfiguration {
            output_dir: output_dir.map(|dir| dir.to_string_lossy().into_owned()),
            ..Default::default()
        }
    }

    fn write_saved_run(folder: &Path, started: &str) {
        std::fs::create_dir(folder).unwrap();
        let report = serde_json::json!({
            "started": started,
            "raw_metrics": {"requests": {}},
        });
        std::fs::write(folder.join(REPORT_JSON), report.to_string()).unwrap();
    }

    fn saved_runs(name: &str) -> PathBuf {
        let parent = temp_dir(name);
        for index in 0..4 {
            write_saved_run(
                &parent.join(format!("run-{index}")),
                &format!("2026-10-22T{}:00:00Z", 10 + index),
            );
        }
        parent
    }

    #[test]
    fn default_folder_is_named_for_the_start_time() {
        let started = jiff::civil::datetime(2026, 10, 9, 14, 12, 3, 0)
            .to_zoned_datetime(jiff::tz::TimeZone::system())
            .unwrap();
        let base = RunFolder::base(&configuration(None), &started);
        assert_eq!(base, Path::new("goose-runs/20261009-141203"));
    }

    /// The first of DIR, DIR-2, DIR-3 that is missing or empty, always
    /// counted on DIR.
    #[test]
    fn folder_holding_files_is_never_reused() {
        let parent = temp_dir("suffix");
        let dir = parent.join("nightly");
        let started = jiff::ZonedDateTime::now();
        let choose = || RunFolder::choose(&configuration(Some(&dir)), &started).unwrap();
        let mut chosen = Vec::new();
        for _ in 0..4 {
            let folder = choose();
            std::fs::write(folder.file("goose.log"), "x").unwrap();
            std::fs::remove_file(folder.file(RESERVED)).unwrap();
            chosen.push(folder.name());
        }
        assert_eq!(chosen, ["nightly", "nightly-2", "nightly-3", "nightly-4"]);

        // An empty folder is used; a file in the way is skipped.
        std::fs::remove_file(parent.join("nightly-3").join("goose.log")).unwrap();
        assert_eq!(choose().name(), "nightly-3");
        std::fs::write(parent.join("nightly-5"), "a file").unwrap();
        std::fs::write(parent.join("nightly-3").join("goose.log"), "x").unwrap();
        assert_eq!(choose().name(), "nightly-6");
        std::fs::remove_dir_all(&parent).ok();
    }

    /// Two runs that choose before either writes never share a folder, and
    /// an empty folder that is already there goes to the first of them.
    #[test]
    fn a_chosen_folder_is_reserved_at_once() {
        let parent = temp_dir("reserve");
        let dir = parent.join("nightly");
        let started = jiff::ZonedDateTime::now();
        let first = RunFolder::choose(&configuration(Some(&dir)), &started).unwrap();
        let second = RunFolder::choose(&configuration(Some(&dir)), &started).unwrap();
        assert_eq!(
            (first.name(), second.name()),
            ("nightly".into(), "nightly-2".into())
        );
        assert!(first.path.is_dir() && second.path.is_dir());

        let empty = parent.join("empty");
        std::fs::create_dir(&empty).unwrap();
        let first = RunFolder::choose(&configuration(Some(&empty)), &started).unwrap();
        let second = RunFolder::choose(&configuration(Some(&empty)), &started).unwrap();
        assert_eq!(
            (first.name(), second.name()),
            ("empty".into(), "empty-2".into())
        );
        std::fs::remove_dir_all(&parent).ok();
    }

    #[test]
    fn writable_check_finds_the_nearest_folder() {
        let parent = temp_dir("writable");
        let folder = RunFolder {
            path: parent.join("a").join("b"),
        };
        folder.check_writable().unwrap();
        // Nothing is left behind, and nothing is created.
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 0);

        std::fs::write(parent.join("a"), "a file").unwrap();
        let error = folder.check_writable().unwrap_err();
        match error {
            GooseError::InvalidOption { option, value, .. } => {
                assert_eq!(option, "--output-dir");
                assert_eq!(value, folder.path.to_string_lossy());
            }
            other => panic!("{:?}", other),
        }
        std::fs::remove_dir_all(&parent).ok();
    }

    /// Rule 5: when the graphs start after the run did, the record says when
    /// and why; when they cover the run, it says nothing.
    #[test]
    fn graphs_start_when_the_graphs_do_not_cover_the_run() {
        let mut attack = GooseAttack::initialize_with_config(configuration(None)).unwrap();
        attack.output.started = Some("2026-10-22T10:00:00Z".parse::<jiff::Timestamp>().unwrap());
        assert_eq!(attack.report_record(false, 0).graphs_start, None);
        attack.output.save_report = true;
        let start = attack.report_record(false, 300).graphs_start.unwrap();
        assert_eq!(start.time, "2026-10-22T10:05:00Z");
        assert!(start
            .reason
            .contains("Save report was off for part of the run"));
        attack.output.save_report = false;
        let start = attack.report_record(false, 300).graphs_start.unwrap();
        assert!(start.reason.starts_with("Save report is off"));
    }

    /// Rule 5: the report written at the end of a run whose graph data no
    /// longer reaches back to its start records where its graphs start.
    #[tokio::test]
    async fn the_end_of_run_report_says_where_its_graphs_start() {
        use crate::test_plan::{TestPlanHistory, TestPlanStepAction};
        let parent = temp_dir("graphs-start");
        let mut attack =
            GooseAttack::initialize_with_config(configuration(Some(&parent.join("run")))).unwrap();
        let started = "2026-10-22T10:00:00Z".parse::<jiff::Timestamp>().unwrap();
        attack.run_in_progress = true;
        attack.output.started = Some(started);
        attack.output.save_report = true;
        attack.output.folder =
            Some(RunFolder::choose(&attack.configuration, &jiff::ZonedDateTime::now()).unwrap());
        for step in [TestPlanStepAction::Increasing, TestPlanStepAction::Finished] {
            attack.metrics.history.push(TestPlanHistory::step(step, 0));
        }
        for second in 0..=900 {
            attack.graph_data.record_users_per_second(1, second);
        }
        attack.graph_data.prune_to_window(600);
        let origin = attack.graph_data.first_second();
        assert!(origin > 0);
        attack.write_end_of_run(false).await.unwrap();
        let report: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(parent.join("run").join(REPORT_JSON)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            report["graphs_start"]["time"],
            rfc3339(started + jiff::SignedDuration::from_secs(origin as i64))
        );
        std::fs::remove_dir_all(&parent).ok();
    }

    /// Rule 11: a report written while the run continues is marked in
    /// progress, has no end, and says so at its top.
    #[test]
    fn a_report_saved_now_is_marked_in_progress() {
        let mut attack = GooseAttack::initialize_with_config(configuration(None)).unwrap();
        attack.run_in_progress = true;
        attack.output.started = Some(jiff::Timestamp::now());
        let record = attack.report_record(true, 0);
        assert!(record.in_progress);
        assert_eq!((record.ended.as_deref(), record.ended_by), (None, None));
        assert_eq!(record.intro(), vec![IN_PROGRESS.to_string()]);
        let record = attack.report_record(false, 0);
        assert!(!record.in_progress);
        assert_eq!(record.ended_by, Some(EndedBy::Completed));
        assert!(record.intro().is_empty());
    }

    /// The graph data is kept whole when a `--report-file` path or Save report
    /// needs it, when the run starts and after Save report is turned on or off.
    #[test]
    fn keeps_full_graph_table() {
        for path in [false, true] {
            for bare in [false, true] {
                for dashboard in [false, true] {
                    let mut report_file = Vec::new();
                    if path {
                        report_file.push("report.html".to_string());
                    }
                    if bare {
                        report_file.push(RUN_FOLDER.to_string());
                    }
                    let mut attack = GooseAttack::initialize_with_config(GooseConfiguration {
                        report_file,
                        dashboard,
                        ..Default::default()
                    })
                    .unwrap();
                    let save = attack.configuration.save_report_at_start();
                    assert_eq!(save, bare || dashboard);
                    for save in [save, !save] {
                        attack.output.save_report = save;
                        assert_eq!(
                            attack.keeps_full_graph(),
                            path || save,
                            "path={path} bare={bare} dashboard={dashboard} save={save}"
                        );
                        // The heatmap's whole run columns do not follow
                        // Save report: a dashboard only run keeps them too.
                        assert_eq!(
                            attack.records_latency_columns(),
                            attack.configuration.records_latency_series(),
                            "path={path} bare={bare} dashboard={dashboard} save={save}"
                        );
                    }
                }
            }
        }
    }

    /// Turning Save report off tells the metrics processor to stop keeping
    /// the whole run's graphs only when no `--report-file` path needs them.
    #[cfg(feature = "dashboard")]
    #[tokio::test]
    #[serial_test::serial]
    async fn save_report_off_keeps_the_graphs_a_path_needs() {
        for (path, sent) in [(true, None), (false, Some(false))] {
            let report_file = if path {
                vec!["report.html".to_string()]
            } else {
                Vec::new()
            };
            let mut attack = GooseAttack::initialize_with_config(GooseConfiguration {
                report_file,
                no_telnet: true,
                no_websocket: true,
                ..Default::default()
            })
            .unwrap();
            let mut run_state = attack.initialize_attack().await.unwrap();
            let (metrics_cmd_tx, metrics_cmd_rx) = flume::unbounded();
            run_state.metrics_cmd_tx = metrics_cmd_tx;
            attack.run_in_progress = true;
            attack.output.save_report = true;
            assert!(attack.control_report(&mut run_state, Some(false), None).ok);
            let keep = metrics_cmd_rx.try_iter().find_map(|command| match command {
                MetricsCommand::KeepGraph { keep, .. } => Some(keep),
                _ => None,
            });
            assert_eq!(keep, sent, "path={path}");
        }
    }

    /// The run's folder goes at its end when the run wrote nothing into it;
    /// otherwise only [`RESERVED`] goes.
    #[test]
    fn a_released_folder_goes_only_when_empty() {
        let parent = temp_dir("release");
        let started = jiff::ZonedDateTime::now();
        let empty =
            RunFolder::choose(&configuration(Some(&parent.join("empty"))), &started).unwrap();
        let mut output = Output::default();
        output.reserved = Some(empty.path.clone());
        output.release_folder();
        assert!(!empty.path.exists());
        let used = RunFolder::choose(&configuration(Some(&parent.join("used"))), &started).unwrap();
        std::fs::write(used.file("goose.log"), "x").unwrap();
        output.reserved = Some(used.path.clone());
        output.release_folder();
        assert!(used.file("goose.log").exists());
        assert!(!used.file(RESERVED).exists());
        std::fs::remove_dir_all(&parent).ok();
    }

    /// A folder report that fails ends the run with an error, unless the
    /// session returns to Idle, which shows the reason instead; a
    /// `--report-file` path that fails is an error either way.
    #[tokio::test]
    async fn a_failed_folder_report_is_an_error_unless_the_session_goes_on() {
        let parent = temp_dir("end-of-run-error");
        let run = |report_file: Vec<String>| {
            let mut attack = GooseAttack::initialize_with_config(GooseConfiguration {
                report_file,
                ..configuration(Some(&parent.join("run")))
            })
            .unwrap();
            let folder =
                RunFolder::choose(&attack.configuration, &jiff::ZonedDateTime::now()).unwrap();
            // A folder where report.html goes, so the write fails.
            std::fs::create_dir(folder.file(REPORT_HTML)).unwrap();
            attack.run_in_progress = true;
            attack.output.started = Some(jiff::Timestamp::now());
            attack.output.save_report = true;
            attack.output.folder = Some(folder);
            attack
        };
        let mut attack = run(Vec::new());
        assert!(attack.write_end_of_run(false).await.is_err());
        let mut attack = run(Vec::new());
        attack.write_end_of_run(true).await.unwrap();
        let error = attack.output.error().unwrap_or_default();
        assert!(error.contains(&*parent.to_string_lossy()), "{}", error);
        let missing = parent.join("missing").join("report.html");
        let mut attack = run(vec![missing.to_string_lossy().into_owned()]);
        assert!(attack.write_end_of_run(true).await.is_err());
        std::fs::remove_dir_all(&parent).ok();
    }

    /// The banner's downloads name only a folder the report routes take.
    #[cfg(feature = "dashboard")]
    #[test]
    fn last_report_name_is_only_a_name_the_routes_take() {
        let mut attack =
            GooseAttack::initialize_with_config(GooseConfiguration::default()).unwrap();
        for (folder, name) in [
            ("goose-runs/nightly", Some("nightly")),
            ("goose-runs/nightly run", None),
        ] {
            attack.output.last_report = Some(folder.to_string());
            assert_eq!(
                attack.report_snapshot().last_report_name.as_deref(),
                name,
                "{}",
                folder
            );
        }
    }

    /// New fields default, so a JSON report from before them loads.
    #[test]
    fn a_record_without_its_fields_loads() {
        let record: RunRecord = serde_json::from_str("{}").unwrap();
        assert_eq!(record, RunRecord::default());
    }

    #[test]
    fn parent_folder_holds_the_run_folder() {
        assert_eq!(parent_folder(&configuration(None)), Path::new("goose-runs"));
        let nested = configuration(Some(Path::new("goose-runs/nightly")));
        assert_eq!(parent_folder(&nested), Path::new("goose-runs"));
        let bare = configuration(Some(Path::new("nightly")));
        assert_eq!(parent_folder(&bare), Path::new("."));
    }

    #[test]
    fn a_gz_name_is_its_inner_format() {
        assert_eq!(without_gz("report.json.gz"), ("report.json", true));
        assert_eq!(without_gz("report.pdf.gz"), ("report.pdf", true));
        assert_eq!(without_gz("report.json"), ("report.json", false));
        // Only one .gz is taken off.
        assert_eq!(without_gz("x.gz.gz"), ("x.gz", true));
    }

    /// A folder's JSON report is its report.json, else its report.json.gz,
    /// and a gzipped report that is cut short is an error, never a panic.
    #[test]
    fn gzipped_reports_are_read_whole_or_not_at_all() {
        use std::io::Write;
        let dir = temp_dir("gz-read");
        let json = dir.join("report.json.gz");
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzip.write_all(br#"{"notes": "zipped"}"#).unwrap();
        let bytes = gzip.finish().unwrap();
        std::fs::write(&json, &bytes).unwrap();
        assert_eq!(crate::metrics::json_report_path(&dir), json);
        let text = crate::metrics::read_report_text(&json).unwrap();
        assert_eq!(text, r#"{"notes": "zipped"}"#);
        std::fs::write(dir.join("report.json"), "{}").unwrap();
        assert_eq!(
            crate::metrics::json_report_path(&dir),
            dir.join("report.json")
        );

        std::fs::write(&json, &bytes[..bytes.len() - 6]).unwrap();
        assert!(crate::metrics::read_report_text(&json).is_err());
        std::fs::write(&json, b"plain text").unwrap();
        assert!(crate::metrics::read_report_text(&json).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn delete_takes_plain_and_gzipped_names() {
        let names = deletable_files();
        for name in [
            "report.json",
            "report.json.gz",
            "goose.log.gz",
            "requests.csv.gz",
        ] {
            assert!(names.iter().any(|n| n == name), "{}", name);
        }
        assert!(!names.iter().any(|n| n.contains('/')));
    }

    /// A run saving into `parent`'s `run-3`, reserved, that keeps `keep` runs.
    fn ending_run(parent: &Path, keep: Option<usize>) -> GooseAttack {
        let saved = parent.join("run-3");
        let mut configuration = configuration(Some(&saved));
        configuration.keep_runs = keep;
        let mut attack = GooseAttack::initialize_with_config(configuration).unwrap();
        attack.run_in_progress = true;
        attack.output.started = Some("2026-10-22T13:00:00Z".parse().unwrap());
        attack.output.save_report = true;
        attack.output.folder = Some(RunFolder {
            path: saved.clone(),
        });
        std::fs::write(saved.join(RESERVED), "").unwrap();
        attack
    }

    #[tokio::test]
    async fn keep_runs_removes_only_runs_older_than_the_newest_n() {
        let parent = saved_runs("keep-two");
        let mut attack = ending_run(&parent, Some(2));
        attack.write_end_of_run(false).await.unwrap();
        for name in ["run-0", "run-1"] {
            assert!(!parent.join(name).exists(), "{}", name);
        }
        for name in ["run-2", "run-3"] {
            assert!(parent.join(name).join(REPORT_JSON).is_file(), "{}", name);
        }
        std::fs::remove_dir_all(&parent).ok();
    }

    /// A saved run that can't be deleted is logged and left, and the run
    /// still ends well.
    #[cfg(unix)]
    #[tokio::test]
    async fn keep_runs_deletion_failure_does_not_fail_the_run() {
        use std::os::unix::fs::PermissionsExt;
        let parent = saved_runs("keep-fails");
        let mut attack = ending_run(&parent, Some(2));
        let locked = parent.join("run-0");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        // A user that ignores permissions, such as root, can't make a deletion fail.
        if std::fs::write(locked.join("probe"), "").is_ok() {
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::remove_dir_all(&parent).ok();
            return;
        }
        let result = attack.write_end_of_run(false).await;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_ok(), "{:?}", result);
        assert!(locked.join(REPORT_JSON).is_file());
        assert!(!parent.join("run-1").exists());
        for name in ["run-2", "run-3"] {
            assert!(parent.join(name).join(REPORT_JSON).is_file(), "{}", name);
        }
        std::fs::remove_dir_all(&parent).ok();
    }

    #[test]
    fn keep_runs_leaves_protected_folders_and_unknown_files() {
        let parent = saved_runs("keep-protected");
        let mut configuration = configuration(Some(&parent.join("run-3")));
        configuration.keep_runs = Some(1);
        std::fs::write(parent.join("run-0").join(RESERVED), "").unwrap();
        std::fs::write(parent.join("run-1").join("keep.txt"), "keep").unwrap();
        std::fs::create_dir(parent.join("no-report")).unwrap();
        std::fs::write(parent.join("no-report").join(REPORT_HTML), "keep").unwrap();
        write_saved_run(&parent.join("not a run"), "2026-10-21T10:00:00Z");
        #[cfg(unix)]
        let outside = {
            let outside = temp_dir("keep-protected-outside");
            write_saved_run(&outside.join("real"), "2026-10-21T10:00:00Z");
            std::os::unix::fs::symlink(outside.join("real"), parent.join("linked")).unwrap();
            outside
        };

        prune_saved_runs(&parent_folder(&configuration), 1);

        assert!(parent.join("run-0").join(REPORT_JSON).is_file());
        assert!(parent.join("run-0").join(RESERVED).is_file());
        assert!(!parent.join("run-1").join(REPORT_JSON).exists());
        assert_eq!(
            std::fs::read_to_string(parent.join("run-1").join("keep.txt")).unwrap(),
            "keep"
        );
        assert!(!parent.join("run-2").exists());
        assert!(parent.join("run-3").join(REPORT_JSON).is_file());
        assert!(parent.join("no-report").join(REPORT_HTML).is_file());
        assert!(parent.join("not a run").join(REPORT_JSON).is_file());
        #[cfg(unix)]
        {
            assert!(parent
                .join("linked")
                .symlink_metadata()
                .unwrap()
                .is_symlink());
            assert!(outside.join("real").join(REPORT_JSON).is_file());
            std::fs::remove_dir_all(&outside).ok();
        }
        std::fs::remove_dir_all(&parent).ok();
    }

    #[tokio::test]
    async fn keep_runs_unset_or_zero_deletes_nothing() {
        for (name, keep) in [("keep-unset", None), ("keep-zero", Some(0))] {
            let parent = saved_runs(name);
            ending_run(&parent, keep)
                .write_end_of_run(false)
                .await
                .unwrap();
            for index in 0..4 {
                assert!(parent
                    .join(format!("run-{index}"))
                    .join(REPORT_JSON)
                    .is_file());
            }
            std::fs::remove_dir_all(&parent).ok();
        }
    }

    /// A report whose `started` parses is listed, and sorted by it, even when
    /// its file's mtime is out of jiff's range; only a report without a good
    /// `started` falls back to the mtime, and is left out when that fails.
    #[test]
    fn a_good_started_does_not_need_the_mtime() {
        let parent = temp_dir("listing-mtime");
        let json = parent.join(REPORT_JSON);
        // Some 12,000 years after 1970: past jiff's last year, 9999.
        let modified = std::time::UNIX_EPOCH
            .checked_add(std::time::Duration::from_secs(380_000_000_000))
            .unwrap();
        assert!(jiff::Timestamp::try_from(modified).is_err());

        let report = serde_json::json!({
            "started": "2026-10-22T10:00:00Z",
            "raw_metrics": {"requests": {}},
        });
        std::fs::write(&json, report.to_string()).unwrap();
        let listed = read_listed(&json, "run", modified).unwrap();
        assert_eq!(listed.name, "run");
        assert_eq!(
            listed.sort_key,
            "2026-10-22T10:00:00Z"
                .parse::<jiff::Timestamp>()
                .unwrap()
                .as_second()
        );

        for started in [serde_json::json!(null), serde_json::json!("not a time")] {
            let report = serde_json::json!({
                "started": started,
                "raw_metrics": {"requests": {}},
            });
            std::fs::write(&json, report.to_string()).unwrap();
            assert!(read_listed(&json, "run", modified).is_none());
            assert_eq!(
                read_listed(&json, "run", std::time::UNIX_EPOCH).map(|l| l.sort_key),
                Some(0)
            );
        }
        std::fs::remove_dir_all(&parent).ok();
    }

    /// A report whose request counts add up past what a u64 holds lists
    /// with its totals saturated rather than overflowing: a Gaggle
    /// manager's report adds up every worker's.
    #[cfg(feature = "dashboard")]
    #[test]
    fn a_report_past_u64_requests_lists_saturated() {
        let parent = temp_dir("listing-saturated");
        let folder = parent.join("run");
        std::fs::create_dir(&folder).unwrap();
        let half = u64::MAX / 2 + 1;
        let report = serde_json::json!({
            "started": "2026-10-22T10:00:00Z",
            "raw_metrics": {"requests": {
                "GET /a": {"success_count": half, "fail_count": half},
                "GET /b": {"success_count": 0, "fail_count": half},
            }},
        });
        std::fs::write(folder.join(REPORT_JSON), report.to_string()).unwrap();
        let listed = list_reports(&parent, None, &mut ListingCache::new()).unwrap();
        assert_eq!(listed[0].requests, u64::MAX);
        assert_eq!(listed[0].failed_requests, u64::MAX);
        std::fs::remove_dir_all(&parent).ok();
    }

    /// Rule 12: a listing parses a report again when it changes, so the
    /// report that replaces one saved now lists as ended, never as running
    /// or incomplete; a report marked in progress is running only for the
    /// run in progress.
    #[cfg(feature = "dashboard")]
    #[test]
    fn a_changed_report_is_listed_again() {
        let parent = temp_dir("listing");
        let folder = parent.join("run");
        std::fs::create_dir(&folder).unwrap();
        let json = folder.join(REPORT_JSON);
        let report = |in_progress: bool, requests: u64| {
            serde_json::json!({
                "in_progress": in_progress,
                "started": "2026-10-22T10:00:00Z",
                "raw_metrics": {"requests": {"GET /": {"success_count": requests, "fail_count": 0}}},
            })
            .to_string()
        };
        let mut cache = ListingCache::new();
        std::fs::write(&json, report(true, 5)).unwrap();
        let listed = list_reports(&parent, Some(&folder), &mut cache).unwrap();
        assert!(listed[0].record.in_progress && listed[0].running);
        assert_eq!(listed[0].requests, 5);
        let listed = list_reports(&parent, None, &mut cache).unwrap();
        assert!(listed[0].record.in_progress && !listed[0].running);

        std::fs::write(&json, report(false, 12345)).unwrap();
        let listed = list_reports(&parent, Some(&folder), &mut cache).unwrap();
        assert!(!listed[0].record.in_progress && !listed[0].running);
        assert_eq!(listed[0].requests, 12345);
        std::fs::remove_dir_all(&parent).ok();
    }

    /// A manager's run record written while a worker's state was a string
    /// loads, each state read as its variant, and writes the same JSON.
    #[test]
    fn gaggle_worker_states_read_and_write_as_before() {
        let written = r#"{"workers":[{"id":0,"name":"a","users":2,"state":"finished"},{"id":1,"name":"b","users":2,"state":"users_exited"},{"id":2,"name":"c","users":1,"state":"lost","lost_at":"2026-10-30T10:00:00Z","lost_reason":"nothing from it for 10 seconds","last_seq":4},{"id":3,"name":"d","users":0,"state":"running"}],"degraded":true}"#;
        let record: GaggleRecord = serde_json::from_str(written).unwrap();
        let states: Vec<GaggleWorkerState> = record.workers.iter().map(|w| w.state).collect();
        assert_eq!(
            states,
            [
                GaggleWorkerState::Finished,
                GaggleWorkerState::UsersExited,
                GaggleWorkerState::Lost,
                GaggleWorkerState::Running
            ]
        );
        assert_eq!(serde_json::to_string(&record).unwrap(), written);
    }

    #[test]
    fn log_names_follow_the_format() {
        assert_eq!(log_file_name("requests", None), "requests.json");
        assert_eq!(
            log_file_name("errors", Some(&GooseLogFormat::Csv)),
            "errors.csv"
        );
        assert_eq!(
            log_file_name("debug", Some(&GooseLogFormat::Pretty)),
            "debug.log"
        );
        assert_eq!(
            log_file_name("scenarios", Some(&GooseLogFormat::Raw)),
            "scenarios.log"
        );
    }
}
