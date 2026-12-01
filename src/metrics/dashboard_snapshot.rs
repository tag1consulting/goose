//! Compact dashboard snapshot DTO and pure builder.
//!
//! Always compiled (no axum dependency). Used by `MetricsCommand::GetDashboardSnapshot`
//! and later by the HTTP dashboard server.

use super::{
    per_second_calculations, GooseErrorMetricAggregate, GooseMetrics, GooseRequestMetricAggregate,
    GooseRequestMetricTimingData, GooseTransactionErrorMetricAggregate, ScenarioMetricAggregate,
    TransactionMetricAggregate,
};
use serde::Serialize;
use std::collections::HashSet;

/// Maximum per-request rows included in a snapshot table.
pub(crate) const MAX_REQUEST_ROWS: usize = 100;
/// Maximum error rows included in a snapshot table.
pub(crate) const MAX_ERROR_ROWS: usize = 50;
/// Default trailing series window length in seconds (5 minutes).
///
/// Consumed by the dashboard HTTP server when issuing GetDashboardSnapshot.
#[cfg_attr(not(feature = "dashboard"), allow(dead_code))]
pub(crate) const SERIES_WINDOW_SECS: u32 = 300;

/// Seconds of graph data a dashboard only run keeps, twice the chart window
/// as a buffer at its edge. A second older than this has left the window,
/// and is folded into the whole run lines once, on every run.
pub(crate) const GRAPH_KEEP_SECS: u32 = SERIES_WINDOW_SECS * 2;

/// Wire format version of [`DashboardSnapshot`]. The dashboard client refuses a
/// snapshot with any other version; bump it on a breaking change to the shape.
pub(crate) const SNAPSHOT_VERSION: u32 = 1;

/// Wire format versioned so UI and server can evolve independently.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct DashboardSnapshot {
    pub version: u32,
    // ts-rs implements TS for jiff 0.2 only; the field is an RFC 3339 string.
    #[cfg_attr(test, ts(type = "string"))]
    pub generated_at: jiff::Timestamp,
    pub goose_version: String,

    pub phase: String,
    /// True while a cancel (Stop, `shutdown`, Ctrl-C) ramps the run down,
    /// until it reaches idle. A test plan's own ramp down leaves it false, so
    /// clients can tell the two `decrease` phases apart.
    pub stopping: bool,
    pub duration_secs: u64,
    /// Users currently running (main-loop active count).
    pub active_users: u64,
    /// Peak concurrent users observed during this run (high-water mark).
    pub maximum_users: u64,
    /// Current test-plan step target — users the attack is increasing or
    /// decreasing toward (not the historical peak).
    pub target_users: u64,
    pub total_users: u64,
    pub hosts: Vec<String>,

    pub aggregate: AggregateMetrics,
    pub requests: Vec<RequestRow>,
    pub errors: Vec<ErrorRow>,
    /// The errors transactions returned, most frequent first, capped at
    /// [`MAX_ERROR_ROWS`].
    pub transaction_errors: Vec<TransactionErrorRow>,
    /// One row per registered scenario, in registration order. Never truncated.
    pub scenarios: Vec<ScenarioRow>,
    /// One row per registered transaction, grouped by scenario, each group in
    /// registration order. Never truncated.
    pub transactions: Vec<TransactionRow>,
    pub series: SeriesWindow,

    pub flags: SnapshotFlags,
    /// The report the run writes: Save report, its folder and paths.
    pub report: SnapshotReport,
    /// The run settings: what the next Start runs, and where the running
    /// test is.
    pub settings: SnapshotSettings,
    /// Time the metrics processor spent draining metrics and building this
    /// snapshot, reported as `last_build_ms` on `/api/v1/health`. Zero when
    /// not built by the processor. Not part of the JSON.
    #[serde(skip)]
    pub build_time: std::time::Duration,
    /// On a Gaggle manager, its workers: their health, how the load is
    /// spread across them, what happened to the Gaggle, and how a change
    /// splits between them. Absent on one process. Added in 0.20.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub gaggle: Option<Box<GaggleSnapshot>>,
}

/// The most worker rows a snapshot holds, most urgent first.
#[cfg_attr(not(feature = "gaggle"), allow(dead_code))]
pub(crate) const MAX_WORKER_ROWS: usize = 100;
/// The most Gaggle events a snapshot holds, newest first.
#[cfg_attr(not(feature = "gaggle"), allow(dead_code))]
pub(crate) const MAX_GAGGLE_EVENTS: usize = 200;
/// The most workers the RPS chart draws on their own; the rest are added
/// up as "others".
#[cfg_attr(not(feature = "gaggle"), allow(dead_code))]
pub(crate) const BY_WORKER_LINES: usize = 8;

/// A Gaggle manager's workers, as the dashboard shows them. Its lists are
/// parallel arrays rather than arrays of objects, which keeps it within
/// 64 KiB at 1,024 workers. Every figure,
/// flag and sentence here comes from the manager's worker health model,
/// which also writes the reports' Workers section; the snapshot reads it,
/// and holds no worker's address, port or token: a worker appears under its
/// name, by default its `HOSTNAME`.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct GaggleSnapshot {
    /// The workers the manager waits for (`--expect-workers`).
    pub expected_workers: u64,
    pub summary: GaggleSummary,
    /// The most urgent workers, at most 100: lost, left out, saturated,
    /// lagging, outlier, then the rest, each group by name.
    pub workers: GaggleRows,
    /// True when `workers` leaves some out; `summary` and `grid` count every
    /// worker.
    pub workers_truncated: bool,
    pub grid: GaggleGrid,
    pub by_worker: GaggleByWorker,
    /// What happened to the Gaggle, newest first, at most 200.
    pub events: GaggleEvents,
    /// True when older events are left out of `events`.
    pub events_truncated: bool,
    pub previews: GagglePreviews,
}

/// The workers counted, and what the health model says of them.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct GaggleSummary {
    pub expected: u64,
    /// Workers running their share now.
    pub running: u64,
    /// Workers stopping, finished, or whose users all exited.
    pub stopped: u64,
    pub lost: u64,
    /// Workers whose metrics the merge leaves out now.
    pub excluded: u64,
    /// Workers saturated, lagging or an outlier now, live: on the last 10
    /// seconds.
    pub saturated: u64,
    pub lagging: u64,
    pub outliers: u64,
    /// Running workers that are neither saturated, lagging nor left out.
    pub healthy: u64,
    /// One sentence naming the workers that need attention now, `null` when
    /// none does: `2 workers need attention: load-17 saturated (CPU 97% for
    /// 42 s), load-31 lost at 03:05 (connection reset). 45 workers healthy.`
    pub attention: Option<String>,
    /// The "Degraded:" sentences the reports would open with now.
    pub degraded: Vec<String>,
    /// The "Check:" sentences the reports would open with now.
    pub checks: Vec<String>,
    /// The last users change: its second, and the users before and after.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub last_users_change: Option<GaggleUsersChange>,
}

/// A users change, as the KPI row's subtitle says it: `+300 at 02:00`.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct GaggleUsersChange {
    pub second: u64,
    pub from: u64,
    pub to: u64,
}

/// The most urgent workers, live, as parallel arrays, one entry per row:
/// their figures over the last 10 seconds and their live flags. Each row's
/// name, state, users, CPU, requests per second and p95 are in the grid, at
/// its `workers` index.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct GaggleRows {
    /// Each row's worker: its index in every array of the grid.
    pub workers: Vec<u64>,
    /// The CPU cores it said its process may use.
    pub cores: Vec<Option<u32>>,
    pub fail_percent: Vec<Option<f64>>,
    pub avg_ms: Vec<Option<f64>>,
    pub requests_per_user_per_second: Vec<Option<f64>>,
    /// Seconds since its last delta was merged, while it runs.
    pub last_delta_secs: Vec<Option<f64>>,
    /// Its live flags, most severe first: `lost`, `excluded`, `saturated`,
    /// `lagging`, `outlier`, `refused` and `missing`.
    pub flags: Vec<Vec<String>>,
    /// While saturated, how long it has been.
    pub saturated_secs: Vec<Option<u64>>,
    /// How far its p95 is from the median of the running workers, in
    /// percent, signed, when past the outlier threshold.
    pub p95_gap_percent: Vec<Option<i32>>,
    /// Why it was lost: an index into `reasons`, as many workers lost at
    /// once share one.
    pub lost_reason: Vec<Option<u32>>,
    /// The run's series second it was lost in.
    pub lost_second: Vec<Option<u64>>,
    /// Every distinct reason `lost_reason` points at.
    pub reasons: Vec<String>,
}

/// Every worker, one entry each in id order, as parallel arrays: the index
/// of a worker's name in `names` is its index in every other array.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct GaggleGrid {
    pub names: Vec<String>,
    /// 0 joining, 1 ready, 2 running, 3 stopping, 4 finished, 5 users
    /// exited, 6 lost.
    pub states: Vec<u8>,
    /// Its most severe live flag: 0 none, 1 excluded, 2 saturated,
    /// 3 lagging, 4 outlier, 5 refused or missing.
    pub flags: Vec<u8>,
    /// Its requests per second over the last 10 seconds as a percent of the
    /// busiest worker's, 0 to 100.
    pub load: Vec<u8>,
    /// The users it runs now.
    pub users: Vec<u64>,
    /// Its CPU use, whole percent, while it runs; -1 when it sends none or
    /// does not run.
    pub cpu: Vec<i32>,
    /// Its requests per second over the last 10 seconds, whole; -1 while it
    /// does not run.
    pub rps: Vec<i64>,
    /// Its p95 over the last 10 seconds, whole milliseconds, 0 under half a
    /// millisecond; -1 without one.
    pub p95: Vec<i64>,
    /// Its requests per user per second's distance from the median of the
    /// running workers, in percent, signed, when past the outlier
    /// threshold; 0 when it is not.
    pub gap: Vec<i32>,
}

/// The RPS chart's lines by worker: the busiest workers over the last 10
/// seconds, each on its own, and the rest added up.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct GaggleByWorker {
    /// At most 8, busiest first.
    pub workers: Vec<String>,
    /// Each worker's requests started in each second of the series window,
    /// from `series.start_second`, as `series.rps` counts them. Every
    /// other worker's together are `series.rps` less these.
    pub rps: Vec<Vec<u64>>,
    /// How many workers `others` adds up.
    pub others_workers: u64,
}

/// What happened to the Gaggle, newest first, as parallel arrays, one
/// entry per event.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct GaggleEvents {
    /// The run's series second each happened in.
    pub seconds: Vec<u64>,
    /// `run_started`, `worker_lost`, `worker_excluded`, `deltas_refused`,
    /// `worker_saturated`, `worker_lagging`, `worker_recovered`,
    /// `users_changed`, `throttle_changed`, `host_changed`,
    /// `throttle_shares_rescaled`, `users_rebalanced`, `stop` or `start`.
    pub kinds: Vec<String>,
    /// A few words for the chart's marker, `users 900` or `load-31 lost`,
    /// for one event of each second within the series window, which the
    /// chart draws: a lost worker's, else the newest; `null` for the rest,
    /// whose label would overlap it.
    pub labels: Vec<Option<String>>,
    /// The sentence the event log keeps.
    pub texts: Vec<String>,
}

/// How a change splits between the running workers now, by step 3's rules:
/// the users each runs and the throttle each takes, as groups of workers
/// with the same value, largest first.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct GagglePreviews {
    /// The workers a change goes to: running, and neither lost nor stopped.
    pub workers: u64,
    pub users: Vec<GaggleSplit>,
    /// `null` without a throttle.
    pub throttle: Option<Vec<GaggleSplit>>,
}

/// `workers` workers each with `value`.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct GaggleSplit {
    pub value: u64,
    pub workers: u64,
}

/// The report the run writes, as the dashboard's report bar shows it.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct SnapshotReport {
    /// Save report: write the run's `report.json` and `report.html` into its
    /// folder.
    pub save: bool,
    /// Include graph data: the JSON report holds the per second graph data.
    pub graph_data: bool,
    /// The current or last run's folder, as given, never made absolute;
    /// `null` before the first run, and for a run that has none.
    pub folder: Option<String>,
    /// The `--report-file` paths, which are always written.
    pub paths: Vec<String>,
    /// The run's `--notes`.
    pub notes: Option<String>,
    /// The folder of the last report written into a run's folder at the end
    /// of a run.
    pub last_report: Option<String>,
    /// The name the report routes take for `last_report`; `null` when they
    /// take none, as for a name with a space.
    pub last_report_name: Option<String>,
    /// Why the last report Goose tried to write into the run's folder
    /// failed, or why the run has no folder.
    pub error: Option<String>,
    /// How many reports Goose has written into a run's folder since the
    /// process started, at the end of a run or by Save report now.
    pub writes: u64,
}

/// The run settings, as the dashboard shows them: what the next Start runs,
/// plus where the running test is in its hold. Names are the command line's
/// flags in snake case, durations whole seconds with a `_secs` suffix, and
/// `null` means unset, so Goose's default applies.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct SnapshotSettings {
    /// The `--host` override, or `null`.
    pub host: Option<String>,
    /// The hosts the next Start will load test, one per scenario from
    /// `--host`, else the scenario's host, else the default host, in the
    /// same form, sorted and deduplicated, as the top level `hosts` (which
    /// keeps meaning the current or last run's). A scenario with no host
    /// from any source adds nothing.
    pub hosts: Vec<String>,
    /// The configured user count, `null` only with a test plan. Not
    /// `target_users`, the count the current step ramps toward.
    pub users: Option<u64>,
    pub increase_rate: Option<f64>,
    pub increase_time_secs: Option<u64>,
    pub decrease_rate: Option<f64>,
    pub decrease_time_secs: Option<u64>,
    /// The hold at full users after the ramp up, not the total run time.
    pub run_time_secs: Option<u64>,
    /// The test plan as `--test-plan` takes it, in canonical form: each
    /// step's duration in whole seconds.
    pub test_plan: Option<String>,
    /// The most requests per second all users make together, `null` without
    /// a throttle. A running load test changes only its rate. Added in 0.20:
    /// optional in the types, so a snapshot shaped before it still checks.
    #[cfg_attr(test, ts(optional = nullable))]
    pub throttle: Option<u64>,
    /// Seconds until the hold ends once it has a fixed end, 0 while a ramp
    /// runs past it. `null` in Idle, during the first ramp up, once the
    /// ramp down starts, with no run time, and with a test plan.
    pub hold_ends_in_secs: Option<u64>,
    /// Where the run is: `idle`, `ramp_up`, `hold`, `hold_until_stopped`,
    /// `ramping_down` or `stopping` for a users ramp; `idle`, `test_plan` or
    /// `stopping` for a test plan.
    #[cfg_attr(
        test,
        ts(
            type = "\"idle\" | \"ramp_up\" | \"hold\" | \"hold_until_stopped\" | \"ramping_down\" | \"test_plan\" | \"stopping\""
        )
    )]
    pub stage: String,
}

impl SnapshotSettings {
    /// No settings and an idle stage, for a snapshot built in a test or
    /// compared by the Gaggle shadow merge.
    #[cfg(any(test, feature = "gaggle"))]
    pub(crate) fn idle() -> Self {
        SnapshotSettings {
            host: None,
            hosts: Vec::new(),
            users: None,
            increase_rate: None,
            increase_time_secs: None,
            decrease_rate: None,
            decrease_time_secs: None,
            run_time_secs: None,
            test_plan: None,
            throttle: None,
            hold_ends_in_secs: None,
            stage: "idle".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct AggregateMetrics {
    pub total_requests: u64,
    pub total_failures: u64,
    pub requests_per_second: f64,
    pub failures_per_second: f64,
    pub failure_rate: f64,
    pub response_time_avg_ms: f64,
    pub response_time_min_ms: u64,
    pub response_time_max_ms: u64,
    pub percentile_ms: Percentiles,
    /// The same times to the microsecond, null without times.
    pub response_time_us: Option<MicrosecondTimes>,
    /// True iff coordinated-omission metrics object is present AND has recorded
    /// at least one CO event (or synthetic request).
    pub co_active: bool,
    pub co_adjusted: Option<CoAdjusted>,
    /// How many measured response times there are, and their total in
    /// microseconds; coordinated omission mitigation's synthetic times are
    /// not among them. Not part of the JSON: read by the dashboard's
    /// Prometheus endpoint.
    #[serde(skip)]
    #[cfg_attr(not(feature = "dashboard"), allow(dead_code))]
    pub measured_count: u64,
    #[serde(skip)]
    #[cfg_attr(not(feature = "dashboard"), allow(dead_code))]
    pub measured_total_us: u64,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct RequestRow {
    pub method: String,
    pub name: String,
    pub request_count: u64,
    pub failure_count: u64,
    pub requests_per_second: f64,
    pub failures_per_second: f64,
    pub response_time_avg_ms: f64,
    pub response_time_min_ms: u64,
    pub response_time_max_ms: u64,
    pub percentile_ms: Percentiles,
    /// The same times to the microsecond, null without times.
    pub response_time_us: Option<MicrosecondTimes>,
    pub status_codes: Vec<(u16, u64)>,
    pub co_adjusted: Option<CoAdjusted>,
    /// True when the response time heatmap can show this request alone:
    /// they are kept for the first 100 request names seen since metrics were
    /// last reset.
    pub has_series: bool,
    /// How many measured response times there are, and their total in
    /// microseconds; coordinated omission mitigation's synthetic times are
    /// not among them. Not part of the JSON: read by the dashboard's
    /// Prometheus endpoint.
    #[serde(skip)]
    #[cfg_attr(not(feature = "dashboard"), allow(dead_code))]
    pub measured_count: u64,
    #[serde(skip)]
    #[cfg_attr(not(feature = "dashboard"), allow(dead_code))]
    pub measured_total_us: u64,
}

/// Metrics for one registered scenario.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct ScenarioRow {
    /// Goose's own scenario index, counted from 0 in registration order. The
    /// dashboard shows it counted from 1.
    pub scenario_index: u64,
    pub scenario_name: String,
    /// Distinct users that ran this scenario since the last metrics reset,
    /// whether or not they finished a run; not only the users running it now.
    pub users: u64,
    /// Completed passes through the scenario's weighted transactions.
    pub run_count: u64,
    pub runs_per_second: f64,
    pub response_time_avg_ms: f64,
    pub response_time_min_ms: u64,
    pub response_time_max_ms: u64,
    pub percentile_ms: Percentiles,
    /// The same times to the microsecond, all 0 without times.
    pub response_time_us: MicrosecondTimes,
}

/// Metrics for one registered transaction.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct TransactionRow {
    /// Goose's own scenario index, counted from 0 in registration order. The
    /// dashboard shows it counted from 1.
    pub scenario_index: u64,
    pub scenario_name: String,
    /// Goose's own transaction index within its scenario, counted from 0 in
    /// registration order. The dashboard shows it counted from 1.
    pub transaction_index: u64,
    /// Empty when the transaction has no name.
    pub transaction_name: String,
    /// Successful plus failed runs.
    pub run_count: u64,
    pub failure_count: u64,
    pub runs_per_second: f64,
    pub failures_per_second: f64,
    pub response_time_avg_ms: f64,
    pub response_time_min_ms: u64,
    pub response_time_max_ms: u64,
    pub percentile_ms: Percentiles,
    /// The same times to the microsecond, all 0 without times.
    pub response_time_us: MicrosecondTimes,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct ErrorRow {
    pub method: String,
    pub name: String,
    pub error: String,
    pub occurrences: u64,
}

/// One row of the transaction errors table: a transaction and an error it
/// returned.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct TransactionErrorRow {
    /// The transaction's number, `scenario.transaction` counted from 1.
    pub transaction: String,
    pub scenario: String,
    /// The transaction's name, empty when it has none.
    pub name: String,
    pub error: String,
    pub occurrences: u64,
}

/// Trailing per-second aggregate series for dashboard charts.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct SeriesWindow {
    /// First exported bucket index in seconds-from-test-start.
    pub start_second: u64,
    pub rps: Vec<f64>,
    pub fps: Vec<f64>,
    pub users: Vec<u64>,
    pub avg_latency_ms: Vec<f64>,
    /// Response times of all requests by second, for the dashboard's
    /// heatmap. Null when percentiles over time are off.
    pub heatmap: Option<Heatmap>,
    /// On a Gaggle manager while a worker still runs, the first second, from
    /// the test start, whose figures may still be arriving from the workers:
    /// from it on each second holds what has arrived so far, and a second
    /// with nothing yet has no data rather than 0. Absent on one process and
    /// once every worker finished or was lost. Added in 0.20.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub provisional_from: Option<u64>,
}

impl SeriesWindow {
    /// Empty window (no series data recorded yet).
    pub(crate) fn empty() -> Self {
        SeriesWindow {
            start_second: 0,
            rps: Vec::new(),
            fps: Vec::new(),
            users: Vec::new(),
            avg_latency_ms: Vec::new(),
            heatmap: None,
            provisional_from: None,
        }
    }
}

/// The line charts over the whole run, the `lines` of `GET /api/v1/whole-run`:
/// at most 600 points, each `width` seconds wide from `start_second`, the
/// newest covering the seconds through `end_second`. Requests and failures
/// per second are each point's mean rate, users the level at the end of the
/// point, and the average response time is weighted by request count.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct WholeRunLines {
    /// The second, from the test start, point 0 begins at.
    pub start_second: u64,
    /// Seconds in each point.
    pub width: u64,
    /// The newest second the points cover: the newest complete one.
    pub end_second: u64,
    pub rps: Vec<f64>,
    pub fps: Vec<f64>,
    pub users: Vec<u64>,
    pub avg_latency_ms: Vec<f64>,
    /// The most users of any second, which a point's level, its last
    /// second's, can leave out.
    pub max_users: u64,
}

/// Response times by second over the trailing window, as counts in Goose's response time buckets. Only the columns that changed since the client's last heatmap are sent: apply them to the columns kept from earlier ones. `since` 0 means every column of the window is here; otherwise a client holding `since` of this `generation` applies the columns, and any other client asks again with its own `heatmap_generation` and `heatmap_since`.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct Heatmap {
    /// Which set of histograms the columns come from. It changes when they
    /// are cleared (metrics reset, or a new test), so a client starts over.
    pub generation: u64,
    /// The newest change these columns include. Send it back as
    /// `heatmap_since` with `heatmap_generation` to get only later changes.
    pub rev: u64,
    /// The `rev` these columns follow on from, or 0 for a whole window.
    pub since: u64,
    /// First second of the window, in seconds from the test start. Columns
    /// before it are dropped.
    pub start_second: u64,
    /// Last second of the window.
    pub end_second: u64,
    /// Seconds from this one on may still be missing their slowest requests,
    /// so they are not drawn yet.
    pub hold_from: u64,
    /// Each row by index, as `[time, lowest, highest]` in microseconds:
    /// the time the row stands for, which is its middle, then the first and
    /// last microsecond the row holds. A longer table replaces a shorter
    /// one; entries never change.
    pub buckets_us: Vec<[u64; 3]>,
    /// The columns that changed, oldest first.
    pub columns: Vec<HeatmapColumn>,
}

/// One second of the heatmap. Bucket counts are flattened pairs, `[index, count, index, count, ...]`, by ascending index, empty buckets left out.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct HeatmapColumn {
    /// The second, from the test start.
    pub second: u64,
    /// Measured response times.
    pub measured: Vec<u64>,
    /// Synthetic times coordinated omission mitigation added to this second.
    /// Empty unless mitigation is on and has recorded an event.
    pub synthetic: Vec<u64>,
}

#[cfg(test)]
impl Heatmap {
    /// The column for `second`, if this heatmap has one.
    pub(crate) fn column(&self, second: u64) -> Option<&HeatmapColumn> {
        self.columns.iter().find(|column| column.second == second)
    }

    /// Requests counted in `second`: measured, then synthetic.
    pub(crate) fn counts(&self, second: u64) -> (u64, u64) {
        self.column(second).map_or((0, 0), |column| {
            (
                HeatmapColumn::total(&column.measured),
                HeatmapColumn::total(&column.synthetic),
            )
        })
    }
}

#[cfg(test)]
impl HeatmapColumn {
    /// The `(index, count)` pairs of flattened bucket counts.
    pub(crate) fn pairs(cells: &[u64]) -> Vec<(u64, u64)> {
        cells.chunks(2).map(|pair| (pair[0], pair[1])).collect()
    }

    /// The sum of flattened bucket counts.
    pub(crate) fn total(cells: &[u64]) -> u64 {
        cells.chunks(2).map(|pair| pair[1]).sum()
    }
}

/// What a client holds of a heatmap: its `generation` and `rev`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HeatmapCursor {
    pub generation: u64,
    pub rev: u64,
}

/// One request's response time heatmap, the body of `GET /api/v1/series`.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct RequestSeries {
    pub method: String,
    pub name: String,
    pub heatmap: Heatmap,
}

/// Response times including the synthetic times coordinated omission mitigation adds. Present only when mitigation has recorded at least one event.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct CoAdjusted {
    pub response_time_avg_ms: f64,
    pub response_time_max_ms: u64,
    pub percentile_ms: Percentiles,
    /// The same times to the microsecond, null without times.
    pub response_time_us: Option<MicrosecondTimes>,
}

impl CoAdjusted {
    fn from_timing_data(data: &GooseRequestMetricTimingData) -> Self {
        let response_time_us = MicrosecondTimes::of(data);
        CoAdjusted {
            response_time_avg_ms: data.average_ms_or_zero(),
            response_time_max_ms: data.maximum_time_ms() as u64,
            percentile_ms: Percentiles::of(response_time_us.as_ref()),
            response_time_us,
        }
    }
}

/// Response times in microseconds, beside the whole milliseconds of the same
/// row: its fastest, slowest and percentiles.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct MicrosecondTimes {
    pub min: u64,
    pub max: u64,
    pub p50: u64,
    pub p95: u64,
    pub p99: u64,
}

impl MicrosecondTimes {
    /// `data`'s times in microseconds, `None` without times.
    fn of(data: &GooseRequestMetricTimingData) -> Option<Self> {
        (data.counter > 0).then(|| MicrosecondTimes {
            min: data.minimum_time_us,
            max: data.maximum_time_us,
            p50: data.percentile_us(0.5),
            p95: data.percentile_us(0.95),
            p99: data.percentile_us(0.99),
        })
    }
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct Percentiles {
    pub p50: u64,
    pub p95: u64,
    pub p99: u64,
}

impl Percentiles {
    fn zero() -> Self {
        Percentiles {
            p50: 0,
            p95: 0,
            p99: 0,
        }
    }

    /// The percentiles of `times` in whole milliseconds, truncated; 0
    /// without times.
    fn of(times: Option<&MicrosecondTimes>) -> Self {
        match times {
            Some(times) => Percentiles {
                p50: times.p50 / 1000,
                p95: times.p95 / 1000,
                p99: times.p99 / 1000,
            },
            None => Self::zero(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(crate) struct SnapshotFlags {
    pub metrics_disabled: bool,
    /// True under `--no-transaction-metrics`, and under `--no-metrics` too;
    /// `transactions` is then empty.
    pub transaction_metrics_disabled: bool,
    /// True under `--no-scenario-metrics`, and under `--no-metrics` too;
    /// `scenarios` is then empty.
    pub scenario_metrics_disabled: bool,
    pub requests_truncated: bool,
    pub errors_truncated: bool,
    pub transaction_errors_truncated: bool,
    pub series_seconds: u32,
    /// True when the dashboard tracks response times by second for its
    /// heatmap: on with `--dashboard` unless `--no-percentiles-over-time` or
    /// `--no-metrics`.
    pub percentiles_over_time: bool,
}

/// Inputs supplied by the metrics processor / main loop when building a snapshot.
pub(crate) struct DashboardSnapshotInput<'a> {
    pub metrics: &'a GooseMetrics,
    pub series: SeriesWindow,
    pub active_users: usize,
    pub maximum_users: usize,
    /// Current plan-step / configured target (see [`DashboardSnapshot::target_users`]).
    pub target_users: usize,
    pub total_users: usize,
    pub phase: String,
    /// See [`DashboardSnapshot::stopping`].
    pub stopping: bool,
    pub series_window_secs: u32,
    pub no_status_codes: bool,
    pub metrics_disabled: bool,
    /// `--no-transaction-metrics`.
    pub no_transaction_metrics: bool,
    /// `--no-scenario-metrics`.
    pub no_scenario_metrics: bool,
    /// See [`DashboardSnapshot::report`].
    pub report: SnapshotReport,
    /// See [`DashboardSnapshot::settings`].
    pub settings: SnapshotSettings,
    /// See [`SnapshotFlags::percentiles_over_time`].
    pub percentiles_over_time: bool,
    /// Keys (`"METHOD name"`) of the requests that have their own latency
    /// series; see [`RequestRow::has_series`].
    pub series_keys: HashSet<&'a str>,
}

/// Build a compact [`DashboardSnapshot`] from live metrics + series window.
pub(crate) fn build_dashboard_snapshot(input: DashboardSnapshotInput<'_>) -> DashboardSnapshot {
    // With `--no-metrics`, document an honest empty state: no tables, no series,
    // and no truncation flags. Runtime still reports phase/user counts.
    if input.metrics_disabled {
        let mut hosts: Vec<String> = input.metrics.hosts.iter().cloned().collect();
        hosts.sort();
        return DashboardSnapshot {
            version: SNAPSHOT_VERSION,
            generated_at: jiff::Timestamp::now(),
            goose_version: env!("CARGO_PKG_VERSION").to_string(),
            phase: input.phase,
            stopping: input.stopping,
            duration_secs: input.metrics.duration as u64,
            active_users: input.active_users as u64,
            maximum_users: input.maximum_users as u64,
            target_users: input.target_users as u64,
            total_users: input.total_users as u64,
            hosts,
            aggregate: AggregateMetrics {
                total_requests: 0,
                total_failures: 0,
                requests_per_second: 0.0,
                failures_per_second: 0.0,
                failure_rate: 0.0,
                response_time_avg_ms: 0.0,
                response_time_min_ms: 0,
                response_time_max_ms: 0,
                percentile_ms: Percentiles::zero(),
                response_time_us: None,
                co_active: false,
                co_adjusted: None,
                measured_count: 0,
                measured_total_us: 0,
            },
            requests: Vec::new(),
            errors: Vec::new(),
            transaction_errors: Vec::new(),
            scenarios: Vec::new(),
            transactions: Vec::new(),
            series: SeriesWindow::empty(),
            flags: SnapshotFlags {
                metrics_disabled: true,
                transaction_metrics_disabled: true,
                scenario_metrics_disabled: true,
                requests_truncated: false,
                errors_truncated: false,
                transaction_errors_truncated: false,
                series_seconds: input.series_window_secs,
                percentiles_over_time: false,
            },
            report: input.report,
            settings: input.settings,
            build_time: std::time::Duration::ZERO,
            gaggle: None,
        };
    }

    let duration = input.metrics.duration;

    let mut aggregate_total_count: usize = 0;
    let mut aggregate_fail_count: usize = 0;
    // Every request's measured times together.
    let mut aggregate = GooseRequestMetricTimingData::new(None);

    let co_active = input
        .metrics
        .coordinated_omission_metrics
        .as_ref()
        .map(|m| m.has_events())
        .unwrap_or(false);
    // Adjusted times across every request, built only while mitigation has
    // events. A request without adjusted data contributes its measured times,
    // which for it are the same thing, as in the console and the reports.
    let mut co_aggregate: Option<GooseRequestMetricTimingData> =
        co_active.then(|| GooseRequestMetricTimingData::new(None));

    // Rank by count first; only materialize full table rows for the top N so
    // high request-name cardinality does not pay percentile/status work ~1 Hz
    // for rows the UI never shows.
    let mut request_rank: Vec<(&str, &GooseRequestMetricAggregate, usize)> =
        Vec::with_capacity(input.metrics.requests.len());
    for (key, request) in &input.metrics.requests {
        let total_count = request.success_count.saturating_add(request.fail_count);
        aggregate_total_count = aggregate_total_count.saturating_add(total_count);
        aggregate_fail_count = aggregate_fail_count.saturating_add(request.fail_count);
        aggregate.merge(&request.raw_data);
        if let Some(co_aggregate) = co_aggregate.as_mut() {
            co_aggregate.merge(
                request
                    .coordinated_omission_data
                    .as_ref()
                    .unwrap_or(&request.raw_data),
            );
        }
        request_rank.push((key.as_str(), request, total_count));
    }

    request_rank.sort_by(|(_, a, a_count), (_, b, b_count)| {
        b_count
            .cmp(a_count)
            .then_with(|| a.method_label().cmp(b.method_label()))
            .then_with(|| a.path.cmp(&b.path))
    });
    let requests_truncated = request_rank.len() > MAX_REQUEST_ROWS;
    request_rank.truncate(MAX_REQUEST_ROWS);
    let request_rows: Vec<RequestRow> = request_rank
        .into_iter()
        .map(|(key, request, _)| {
            request_row_from_aggregate(
                request,
                duration,
                input.no_status_codes,
                co_active,
                input.series_keys.contains(key),
            )
        })
        .collect();

    let mut error_rank: Vec<&GooseErrorMetricAggregate> = input.metrics.errors.values().collect();
    error_rank.sort_by(|a, b| {
        b.occurrences
            .cmp(&a.occurrences)
            .then_with(|| a.method_label().cmp(b.method_label()))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.error.cmp(&b.error))
    });
    let errors_truncated = error_rank.len() > MAX_ERROR_ROWS;
    error_rank.truncate(MAX_ERROR_ROWS);
    let error_rows: Vec<ErrorRow> = error_rank
        .into_iter()
        .map(error_row_from_aggregate)
        .collect();

    let mut transaction_error_rank: Vec<&GooseTransactionErrorMetricAggregate> =
        input.metrics.transaction_errors.values().collect();
    transaction_error_rank.sort_by(|a, b| {
        b.occurrences
            .cmp(&a.occurrences)
            .then_with(|| a.scenario_index.cmp(&b.scenario_index))
            .then_with(|| a.transaction_index.cmp(&b.transaction_index))
            .then_with(|| a.error.cmp(&b.error))
    });
    let transaction_errors_truncated = transaction_error_rank.len() > MAX_ERROR_ROWS;
    transaction_error_rank.truncate(MAX_ERROR_ROWS);
    let transaction_error_rows: Vec<TransactionErrorRow> = transaction_error_rank
        .into_iter()
        .map(|error| TransactionErrorRow {
            transaction: error.transaction_number(),
            scenario: error.scenario_name.clone(),
            name: error.transaction_name.clone(),
            error: error.error.clone(),
            occurrences: error.occurrences as u64,
        })
        .collect();

    // Every registered scenario and transaction gets a row: their number is
    // fixed by the load test's code, so there is no cap.
    let scenario_rows: Vec<ScenarioRow> = if input.no_scenario_metrics {
        Vec::new()
    } else {
        input
            .metrics
            .scenarios
            .iter()
            .map(|scenario| scenario_row_from_aggregate(scenario, duration))
            .collect()
    };
    let transaction_rows: Vec<TransactionRow> = if input.no_transaction_metrics {
        Vec::new()
    } else {
        input
            .metrics
            .transactions
            .iter()
            .flatten()
            .map(|transaction| transaction_row_from_aggregate(transaction, duration))
            .collect()
    };

    let (rps, fps) = per_second_calculations(duration, aggregate_total_count, aggregate_fail_count);
    let failure_rate = if aggregate_total_count > 0 {
        aggregate_fail_count as f64 / aggregate_total_count as f64
    } else {
        0.0
    };
    let response_time_avg_ms = aggregate.average_ms_or_zero();
    let response_time_us = MicrosecondTimes::of(&aggregate);

    let mut hosts: Vec<String> = input.metrics.hosts.iter().cloned().collect();
    hosts.sort();

    DashboardSnapshot {
        version: SNAPSHOT_VERSION,
        generated_at: jiff::Timestamp::now(),
        goose_version: env!("CARGO_PKG_VERSION").to_string(),
        phase: input.phase,
        stopping: input.stopping,
        duration_secs: duration as u64,
        active_users: input.active_users as u64,
        maximum_users: input.maximum_users as u64,
        target_users: input.target_users as u64,
        total_users: input.total_users as u64,
        hosts,
        aggregate: AggregateMetrics {
            total_requests: aggregate_total_count as u64,
            total_failures: aggregate_fail_count as u64,
            requests_per_second: rps as f64,
            failures_per_second: fps as f64,
            failure_rate,
            response_time_avg_ms,
            response_time_min_ms: aggregate.minimum_time_ms() as u64,
            response_time_max_ms: aggregate.maximum_time_ms() as u64,
            percentile_ms: Percentiles::of(response_time_us.as_ref()),
            response_time_us,
            co_active,
            co_adjusted: co_aggregate.as_ref().map(CoAdjusted::from_timing_data),
            measured_count: aggregate.counter as u64,
            measured_total_us: aggregate.total_time_us,
        },
        requests: request_rows,
        errors: error_rows,
        transaction_errors: transaction_error_rows,
        scenarios: scenario_rows,
        transactions: transaction_rows,
        series: input.series,
        flags: SnapshotFlags {
            metrics_disabled: false,
            transaction_metrics_disabled: input.no_transaction_metrics,
            scenario_metrics_disabled: input.no_scenario_metrics,
            requests_truncated,
            errors_truncated,
            transaction_errors_truncated,
            series_seconds: input.series_window_secs,
            percentiles_over_time: input.percentiles_over_time,
        },
        report: input.report,
        settings: input.settings,
        build_time: std::time::Duration::ZERO,
        gaggle: None,
    }
}

fn request_row_from_aggregate(
    request: &GooseRequestMetricAggregate,
    duration: usize,
    no_status_codes: bool,
    co_active: bool,
    has_series: bool,
) -> RequestRow {
    let total_count = request.success_count + request.fail_count;
    let (rps, fps) = per_second_calculations(duration, total_count, request.fail_count);
    let avg = request.raw_data.average_ms_or_zero();
    let response_time_us = MicrosecondTimes::of(&request.raw_data);
    let status_codes = if no_status_codes {
        Vec::new()
    } else {
        let mut codes: Vec<(u16, u64)> = request
            .status_code_counts
            .iter()
            .map(|(&code, &count)| (code, count as u64))
            .collect();
        codes.sort_by_key(|(code, _)| *code);
        codes
    };

    RequestRow {
        method: request.method_label().to_string(),
        name: request.path.clone(),
        request_count: total_count as u64,
        failure_count: request.fail_count as u64,
        requests_per_second: rps as f64,
        failures_per_second: fps as f64,
        response_time_avg_ms: avg,
        response_time_min_ms: request.raw_data.minimum_time_ms() as u64,
        response_time_max_ms: request.raw_data.maximum_time_ms() as u64,
        percentile_ms: Percentiles::of(response_time_us.as_ref()),
        response_time_us,
        status_codes,
        co_adjusted: if co_active {
            request
                .coordinated_omission_data
                .as_ref()
                .map(CoAdjusted::from_timing_data)
        } else {
            None
        },
        has_series,
        measured_count: request.raw_data.counter as u64,
        measured_total_us: request.raw_data.total_time_us,
    }
}

fn scenario_row_from_aggregate(scenario: &ScenarioMetricAggregate, duration: usize) -> ScenarioRow {
    let times = &scenario.run_times;
    let (runs_per_second, _) = per_second_calculations(duration, times.counter, 0);
    let response_time_us = MicrosecondTimes::of(times);
    ScenarioRow {
        scenario_index: scenario.index as u64,
        scenario_name: scenario.name.to_string(),
        users: scenario.users.len() as u64,
        run_count: times.counter as u64,
        runs_per_second: runs_per_second as f64,
        response_time_avg_ms: times.average_ms_or_zero(),
        response_time_min_ms: times.minimum_time_ms() as u64,
        response_time_max_ms: times.maximum_time_ms() as u64,
        percentile_ms: Percentiles::of(response_time_us.as_ref()),
        response_time_us: response_time_us.unwrap_or_default(),
    }
}

fn transaction_row_from_aggregate(
    transaction: &TransactionMetricAggregate,
    duration: usize,
) -> TransactionRow {
    let run_count = transaction.success_count + transaction.fail_count;
    let (runs_per_second, failures_per_second) =
        per_second_calculations(duration, run_count, transaction.fail_count);
    let response_time_us = MicrosecondTimes::of(&transaction.run_times);
    TransactionRow {
        scenario_index: transaction.scenario_index as u64,
        scenario_name: transaction.scenario_name.to_string(),
        transaction_index: transaction.transaction_index as u64,
        transaction_name: transaction
            .transaction_name
            .name_for_transaction()
            .to_string(),
        run_count: run_count as u64,
        failure_count: transaction.fail_count as u64,
        runs_per_second: runs_per_second as f64,
        failures_per_second: failures_per_second as f64,
        response_time_avg_ms: transaction.run_times.average_ms_or_zero(),
        response_time_min_ms: transaction.run_times.minimum_time_ms() as u64,
        response_time_max_ms: transaction.run_times.maximum_time_ms() as u64,
        percentile_ms: Percentiles::of(response_time_us.as_ref()),
        response_time_us: response_time_us.unwrap_or_default(),
    }
}

fn error_row_from_aggregate(error: &GooseErrorMetricAggregate) -> ErrorRow {
    ErrorRow {
        method: error.method_label().to_string(),
        name: error.name.clone(),
        error: error.error.clone(),
        occurrences: error.occurrences as u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goose::{GooseMethod, TransactionName};
    use crate::metrics::coordinated_omission::CoordinatedOmissionMetrics;
    use crate::metrics::GooseCoordinatedOmissionMitigation;
    use crate::metrics::GooseRequestMetricAggregate;
    use std::sync::Arc;
    use std::time::Duration;

    fn empty_metrics() -> GooseMetrics {
        GooseMetrics::default()
    }

    fn make_request(
        path: &str,
        successes: usize,
        failures: usize,
        times: &[(usize, usize)],
    ) -> GooseRequestMetricAggregate {
        let mut agg = GooseRequestMetricAggregate::new(path, GooseMethod::Get, 0, "");
        agg.success_count = successes;
        agg.fail_count = failures;
        for &(time, count) in times {
            for _ in 0..count {
                agg.raw_data.record_time(time as u64);
            }
        }
        agg
    }

    #[test]
    fn builder_empty_metrics() {
        let metrics = empty_metrics();
        let snap = build_dashboard_snapshot(DashboardSnapshotInput {
            metrics: &metrics,
            series: SeriesWindow::empty(),
            active_users: 0,
            maximum_users: 10,
            target_users: 10,
            total_users: 10,
            phase: "idle".to_string(),
            stopping: false,
            series_window_secs: SERIES_WINDOW_SECS,
            no_status_codes: false,
            metrics_disabled: false,
            no_transaction_metrics: false,
            no_scenario_metrics: false,
            report: SnapshotReport::default(),
            settings: SnapshotSettings::idle(),
            percentiles_over_time: false,
            series_keys: HashSet::new(),
        });
        assert_eq!(snap.version, 1);
        assert_eq!(snap.phase, "idle");
        assert_eq!(snap.maximum_users, 10);
        assert_eq!(snap.target_users, 10);
        assert_eq!(snap.aggregate.total_requests, 0);
        assert!(!snap.aggregate.co_active);
        assert!(snap.requests.is_empty());
        assert!(snap.errors.is_empty());
        assert!(!snap.flags.requests_truncated);
        assert!(!snap.flags.errors_truncated);
        assert_eq!(snap.flags.series_seconds, SERIES_WINDOW_SECS);
    }

    #[test]
    fn builder_caps_request_and_error_rows() {
        let mut metrics = empty_metrics();
        metrics.duration = 10;
        for i in 0..(MAX_REQUEST_ROWS + 25) {
            let path = format!("/path-{i}");
            // Higher index → more requests so sort order is deterministic.
            let count = i + 1;
            metrics.requests.insert(
                format!("GET {path}"),
                make_request(&path, count, 0, &[(10, count)]),
            );
        }
        for i in 0..(MAX_ERROR_ROWS + 10) {
            let key = format!("err-{i}");
            let mut err = GooseErrorMetricAggregate::new(
                GooseMethod::Get,
                format!("/e{i}"),
                format!("error {i}"),
                "",
            );
            err.occurrences = i + 1;
            metrics.errors.insert(key, err);
        }

        let snap = build_dashboard_snapshot(DashboardSnapshotInput {
            metrics: &metrics,
            series: SeriesWindow::empty(),
            active_users: 5,
            maximum_users: 5,
            target_users: 5,
            total_users: 5,
            phase: "maintain".to_string(),
            stopping: false,
            series_window_secs: 60,
            no_status_codes: true,
            metrics_disabled: false,
            no_transaction_metrics: false,
            no_scenario_metrics: false,
            report: SnapshotReport::default(),
            settings: SnapshotSettings::idle(),
            percentiles_over_time: false,
            series_keys: HashSet::new(),
        });

        assert_eq!(snap.requests.len(), MAX_REQUEST_ROWS);
        assert!(snap.flags.requests_truncated);
        // Top row should be the highest count.
        assert_eq!(
            snap.requests[0].request_count,
            (MAX_REQUEST_ROWS + 25) as u64
        );
        assert!(snap.requests[0].status_codes.is_empty());

        assert_eq!(snap.errors.len(), MAX_ERROR_ROWS);
        assert!(snap.flags.errors_truncated);
        assert_eq!(snap.errors[0].occurrences, (MAX_ERROR_ROWS + 10) as u64);
    }

    #[test]
    fn co_active_requires_events_not_just_enabled() {
        let mut metrics = empty_metrics();
        // Mitigation enabled but zero events → co_active false.
        metrics.coordinated_omission_metrics = Some(CoordinatedOmissionMetrics::new(
            GooseCoordinatedOmissionMitigation::Average,
        ));
        let snap = build_dashboard_snapshot(DashboardSnapshotInput {
            metrics: &metrics,
            series: SeriesWindow::empty(),
            active_users: 0,
            maximum_users: 0,
            target_users: 0,
            total_users: 0,
            phase: "maintain".to_string(),
            stopping: false,
            series_window_secs: 300,
            no_status_codes: false,
            metrics_disabled: false,
            no_transaction_metrics: false,
            no_scenario_metrics: false,
            report: SnapshotReport::default(),
            settings: SnapshotSettings::idle(),
            percentiles_over_time: false,
            series_keys: HashSet::new(),
        });
        assert!(!snap.aggregate.co_active);

        // Record a CO event → co_active true.
        metrics
            .coordinated_omission_metrics
            .as_mut()
            .unwrap()
            .record_co_event(
                Duration::from_millis(100),
                Duration::from_millis(1000),
                5,
                0,
                "scenario".to_string(),
            );
        let snap = build_dashboard_snapshot(DashboardSnapshotInput {
            metrics: &metrics,
            series: SeriesWindow::empty(),
            active_users: 0,
            maximum_users: 0,
            target_users: 0,
            total_users: 0,
            phase: "maintain".to_string(),
            stopping: false,
            series_window_secs: 300,
            no_status_codes: false,
            metrics_disabled: false,
            no_transaction_metrics: false,
            no_scenario_metrics: false,
            report: SnapshotReport::default(),
            settings: SnapshotSettings::idle(),
            percentiles_over_time: false,
            series_keys: HashSet::new(),
        });
        assert!(snap.aggregate.co_active);
    }

    fn co_input(metrics: &GooseMetrics) -> DashboardSnapshotInput<'_> {
        DashboardSnapshotInput {
            metrics,
            series: SeriesWindow::empty(),
            active_users: 0,
            maximum_users: 0,
            target_users: 0,
            total_users: 0,
            phase: "maintain".to_string(),
            stopping: false,
            series_window_secs: 300,
            no_status_codes: false,
            metrics_disabled: false,
            no_transaction_metrics: false,
            no_scenario_metrics: false,
            report: SnapshotReport::default(),
            settings: SnapshotSettings::idle(),
            percentiles_over_time: false,
            series_keys: HashSet::new(),
        }
    }

    /// "/a" has 20 real times of 10 ms and 2 synthetic times of 5000 ms; "/b"
    /// has 10 real times of 20 ms and never needed backfill.
    fn add_co_requests(metrics: &mut GooseMetrics) {
        let mut a = GooseRequestMetricAggregate::new("/a", GooseMethod::Get, 0, "");
        a.success_count = 20;
        for _ in 0..20 {
            a.record_time(10, false);
        }
        a.record_time(5000, true);
        a.record_time(5000, true);
        metrics.requests.insert("GET /a".to_string(), a);
        metrics
            .requests
            .insert("GET /b".to_string(), make_request("/b", 10, 0, &[(20, 10)]));
    }

    fn record_one_co_event(metrics: &mut GooseMetrics) {
        metrics
            .coordinated_omission_metrics
            .as_mut()
            .unwrap()
            .record_co_event(
                Duration::from_millis(100),
                Duration::from_millis(1000),
                5,
                0,
                "scenario".to_string(),
            );
    }

    #[test]
    fn co_adjusted_carries_synthetic_times_and_percentile_ms_stays_measured() {
        let mut metrics = empty_metrics();
        metrics.coordinated_omission_metrics = Some(CoordinatedOmissionMetrics::new(
            GooseCoordinatedOmissionMitigation::Average,
        ));
        record_one_co_event(&mut metrics);
        add_co_requests(&mut metrics);
        let snap = build_dashboard_snapshot(co_input(&metrics));
        assert!(snap.aggregate.co_active);

        // Row "/a": adjusted includes the synthetic times, measured does not.
        let a = snap.requests.iter().find(|r| r.name == "/a").unwrap();
        assert_eq!(a.percentile_ms.p95, 10);
        assert_eq!(a.percentile_ms.p99, 10);
        assert_eq!(a.response_time_avg_ms, 10.0);
        assert_eq!(a.response_time_max_ms, 10);
        let a_co = a.co_adjusted.as_ref().expect("/a has adjusted data");
        assert_eq!(a_co.percentile_ms.p50, 10);
        assert_eq!(a_co.percentile_ms.p95, 5000);
        assert_eq!(a_co.percentile_ms.p99, 5000);
        assert_eq!(a_co.response_time_max_ms, 5000);
        assert!((a_co.response_time_avg_ms - 10_200.0 / 22.0).abs() < 1e-9);

        // Row "/b" never needed backfill, so it has no adjusted values.
        let b = snap.requests.iter().find(|r| r.name == "/b").unwrap();
        assert!(b.co_adjusted.is_none());

        // The aggregate: measured percentiles stay measured.
        assert_eq!(snap.aggregate.percentile_ms.p99, 20);
        assert_eq!(snap.aggregate.response_time_max_ms, 20);
        // Adjusted aggregate: "/a" adjusted times plus "/b" raw times (the
        // fallback), 32 times totalling 10400 ms.
        let agg_co = snap.aggregate.co_adjusted.as_ref().expect("adjusted");
        assert_eq!(agg_co.percentile_ms.p50, 10);
        assert_eq!(agg_co.percentile_ms.p95, 20);
        assert_eq!(agg_co.percentile_ms.p99, 5000);
        assert_eq!(agg_co.response_time_max_ms, 5000);
        assert!((agg_co.response_time_avg_ms - 10_400.0 / 32.0).abs() < 1e-9);
    }

    #[test]
    fn co_adjusted_absent_without_mitigation_events() {
        // Mitigation off.
        let mut metrics = empty_metrics();
        add_co_requests(&mut metrics);
        let snap = build_dashboard_snapshot(co_input(&metrics));
        assert!(snap.aggregate.co_adjusted.is_none());
        assert!(snap.requests.iter().all(|r| r.co_adjusted.is_none()));

        // Mitigation on, no events recorded.
        metrics.coordinated_omission_metrics = Some(CoordinatedOmissionMetrics::new(
            GooseCoordinatedOmissionMitigation::Average,
        ));
        let snap = build_dashboard_snapshot(co_input(&metrics));
        assert!(!snap.aggregate.co_active);
        assert!(snap.aggregate.co_adjusted.is_none());
        assert!(snap.requests.iter().all(|r| r.co_adjusted.is_none()));
    }

    #[test]
    fn builder_aggregates_request_counts_and_percentiles() {
        let mut metrics = empty_metrics();
        metrics.duration = 10;
        metrics
            .requests
            .insert("GET /a".to_string(), make_request("/a", 8, 2, &[(20, 10)]));
        metrics
            .requests
            .insert("GET /b".to_string(), make_request("/b", 5, 0, &[(40, 5)]));

        let snap = build_dashboard_snapshot(DashboardSnapshotInput {
            metrics: &metrics,
            series: SeriesWindow::empty(),
            active_users: 3,
            maximum_users: 10,
            target_users: 10,
            total_users: 10,
            phase: "increase".to_string(),
            stopping: false,
            series_window_secs: 300,
            no_status_codes: false,
            metrics_disabled: false,
            no_transaction_metrics: false,
            no_scenario_metrics: false,
            report: SnapshotReport::default(),
            settings: SnapshotSettings::idle(),
            percentiles_over_time: false,
            series_keys: HashSet::new(),
        });

        assert_eq!(snap.aggregate.total_requests, 15);
        assert_eq!(snap.aggregate.total_failures, 2);
        assert!((snap.aggregate.requests_per_second - 1.5).abs() < 0.001);
        assert!((snap.aggregate.failure_rate - (2.0 / 15.0)).abs() < 0.0001);
        assert_eq!(snap.requests.len(), 2);
        assert_eq!(snap.requests[0].name, "/a");
        assert_eq!(snap.requests[0].request_count, 10);
        assert_eq!(snap.active_users, 3);
        assert_eq!(snap.target_users, 10);
        assert!(snap.aggregate.response_time_avg_ms > 0.0);
        assert!(snap.aggregate.percentile_ms.p50 > 0);
    }

    #[test]
    fn metrics_disabled_forces_empty_tables_and_series() {
        let mut metrics = empty_metrics();
        metrics.duration = 42;
        metrics.hosts.insert("https://example.com".to_string());
        metrics
            .requests
            .insert("GET /a".to_string(), make_request("/a", 8, 2, &[(20, 10)]));
        let mut err = GooseErrorMetricAggregate::new(
            GooseMethod::Get,
            "/a".to_string(),
            "boom".to_string(),
            "",
        );
        err.occurrences = 3;
        metrics.errors.insert("err".to_string(), err);
        add_scenario_metrics(&mut metrics);

        let series = SeriesWindow {
            start_second: 10,
            rps: vec![1.0, 2.0],
            fps: vec![0.0, 0.5],
            users: vec![1, 2],
            avg_latency_ms: vec![10.0, 20.0],
            heatmap: None,
            provisional_from: None,
        };

        let snap = build_dashboard_snapshot(DashboardSnapshotInput {
            metrics: &metrics,
            series,
            active_users: 7,
            maximum_users: 10,
            target_users: 10,
            total_users: 10,
            phase: "maintain".to_string(),
            stopping: true,
            series_window_secs: 120,
            no_status_codes: false,
            metrics_disabled: true,
            no_transaction_metrics: false,
            no_scenario_metrics: false,
            report: SnapshotReport::default(),
            settings: SnapshotSettings::idle(),
            percentiles_over_time: false,
            series_keys: HashSet::new(),
        });

        assert!(snap.flags.metrics_disabled);
        assert!(!snap.flags.requests_truncated);
        assert!(!snap.flags.errors_truncated);
        assert_eq!(snap.flags.series_seconds, 120);
        assert!(snap.requests.is_empty());
        assert!(snap.errors.is_empty());
        assert!(snap.scenarios.is_empty());
        assert!(snap.transactions.is_empty());
        assert!(snap.flags.transaction_metrics_disabled);
        assert!(snap.flags.scenario_metrics_disabled);
        assert_eq!(snap.series, SeriesWindow::empty());
        assert_eq!(snap.aggregate.total_requests, 0);
        assert_eq!(snap.aggregate.total_failures, 0);
        assert!(!snap.aggregate.co_active);
        // Runtime context is still honest.
        assert_eq!(snap.phase, "maintain");
        assert!(snap.stopping);
        assert_eq!(snap.duration_secs, 42);
        assert_eq!(snap.active_users, 7);
        assert_eq!(snap.target_users, 10);
        assert_eq!(snap.hosts, vec!["https://example.com".to_string()]);
    }

    fn make_transaction(
        scenario_index: usize,
        scenario_name: &str,
        transaction_index: usize,
        transaction_name: &str,
        times: &[(u64, bool)],
    ) -> TransactionMetricAggregate {
        let mut agg = TransactionMetricAggregate::new(
            scenario_index,
            Arc::from(scenario_name),
            transaction_index,
            TransactionName::TransactionOnly(Arc::from(transaction_name)),
        );
        for &(time, success) in times {
            agg.set_time(time, success);
        }
        agg
    }

    fn make_scenario(index: usize, name: &str, runs: &[(u64, usize)]) -> ScenarioMetricAggregate {
        let mut agg = ScenarioMetricAggregate::new(index, Arc::from(name));
        for &(time, user) in runs {
            agg.update(time, user);
        }
        agg
    }

    /// Two scenarios of two transactions each, the second transaction of the
    /// first scenario with failures.
    fn add_scenario_metrics(metrics: &mut GooseMetrics) {
        metrics.scenarios = vec![
            make_scenario(0, "Alpha", &[(100, 0), (200, 1), (300, 0), (400, 1)]),
            make_scenario(1, "Beta", &[(50, 2), (70, 2)]),
        ];
        metrics.transactions = vec![
            vec![
                make_transaction(
                    0,
                    "Alpha",
                    0,
                    "login",
                    &[(10, true), (20, true), (30, true)],
                ),
                make_transaction(
                    0,
                    "Alpha",
                    1,
                    "",
                    &[(40, true), (60, false), (80, false), (100, true)],
                ),
            ],
            vec![
                make_transaction(1, "Beta", 0, "front", &[(5, true)]),
                make_transaction(1, "Beta", 1, "about", &[]),
            ],
        ];
    }

    fn scenario_input(metrics: &GooseMetrics) -> DashboardSnapshotInput<'_> {
        DashboardSnapshotInput {
            metrics,
            series: SeriesWindow::empty(),
            active_users: 3,
            maximum_users: 3,
            target_users: 3,
            total_users: 3,
            phase: "maintain".to_string(),
            stopping: false,
            series_window_secs: SERIES_WINDOW_SECS,
            no_status_codes: false,
            metrics_disabled: false,
            no_transaction_metrics: false,
            no_scenario_metrics: false,
            report: SnapshotReport::default(),
            settings: SnapshotSettings::idle(),
            percentiles_over_time: false,
            series_keys: HashSet::new(),
        }
    }

    #[test]
    fn builder_scenario_and_transaction_rows() {
        let mut metrics = empty_metrics();
        metrics.duration = 4;
        add_scenario_metrics(&mut metrics);
        let snap = build_dashboard_snapshot(scenario_input(&metrics));

        assert!(!snap.flags.scenario_metrics_disabled);
        assert!(!snap.flags.transaction_metrics_disabled);

        let names: Vec<&str> = snap
            .scenarios
            .iter()
            .map(|s| s.scenario_name.as_str())
            .collect();
        assert_eq!(names, vec!["Alpha", "Beta"]);
        let alpha = &snap.scenarios[0];
        assert_eq!(alpha.scenario_index, 0);
        assert_eq!(alpha.users, 2);
        assert_eq!(alpha.run_count, 4);
        assert!((alpha.runs_per_second - 1.0).abs() < 1e-9);
        assert!((alpha.response_time_avg_ms - 250.0).abs() < 1e-9);
        assert_eq!(alpha.response_time_min_ms, 100);
        assert_eq!(alpha.response_time_max_ms, 400);
        // 200 ms is reported as the middle of its bucket, 199.68 ms, which
        // is 199 in whole milliseconds.
        assert_eq!(alpha.percentile_ms.p50, 199);
        // Shown rounded, as 200.
        assert_eq!(alpha.response_time_us.p50, 199_680);
        assert_eq!(
            crate::metrics::format_micros(alpha.response_time_us.p50, true),
            "200"
        );
        assert_eq!(alpha.percentile_ms.p95, 400);
        assert_eq!(alpha.percentile_ms.p99, 400);
        let beta = &snap.scenarios[1];
        assert_eq!(beta.scenario_index, 1);
        assert_eq!(beta.users, 1);
        assert_eq!(beta.run_count, 2);
        assert!((beta.response_time_avg_ms - 60.0).abs() < 1e-9);

        let order: Vec<(u64, u64)> = snap
            .transactions
            .iter()
            .map(|t| (t.scenario_index, t.transaction_index))
            .collect();
        assert_eq!(order, vec![(0, 0), (0, 1), (1, 0), (1, 1)]);

        let login = &snap.transactions[0];
        assert_eq!(login.scenario_name, "Alpha");
        assert_eq!(login.transaction_name, "login");
        assert_eq!(login.run_count, 3);
        assert_eq!(login.failure_count, 0);
        assert!((login.runs_per_second - 0.75).abs() < 1e-6);
        assert_eq!(login.failures_per_second, 0.0);
        assert!((login.response_time_avg_ms - 20.0).abs() < 1e-9);
        assert_eq!(login.response_time_min_ms, 10);
        assert_eq!(login.response_time_max_ms, 30);
        assert_eq!(login.percentile_ms.p50, 20);
        assert_eq!(login.percentile_ms.p99, 30);

        let failing = &snap.transactions[1];
        assert_eq!(failing.transaction_name, "");
        assert_eq!(failing.run_count, 4);
        assert_eq!(failing.failure_count, 2);
        assert!((failing.runs_per_second - 1.0).abs() < 1e-6);
        assert!((failing.failures_per_second - 0.5).abs() < 1e-6);
        assert!((failing.response_time_avg_ms - 70.0).abs() < 1e-9);
        assert_eq!(failing.response_time_min_ms, 40);
        assert_eq!(failing.response_time_max_ms, 100);
        assert_eq!(failing.percentile_ms.p50, 60);
        assert_eq!(failing.percentile_ms.p95, 100);

        let never_run = &snap.transactions[3];
        assert_eq!(never_run.scenario_name, "Beta");
        assert_eq!(never_run.transaction_name, "about");
        assert_eq!(never_run.run_count, 0);
        assert_eq!(never_run.response_time_avg_ms, 0.0);
        assert_eq!(never_run.percentile_ms.p50, 0);
    }

    #[test]
    fn never_run_scenario_serializes_without_null() {
        let mut metrics = empty_metrics();
        metrics.scenarios = vec![make_scenario(0, "Idle", &[])];
        metrics.transactions = vec![vec![make_transaction(0, "Idle", 0, "t", &[])]];
        let snap = build_dashboard_snapshot(scenario_input(&metrics));
        let scenario = &snap.scenarios[0];
        assert_eq!(scenario.run_count, 0);
        assert_eq!(scenario.users, 0);
        assert_eq!(scenario.runs_per_second, 0.0);
        assert_eq!(scenario.response_time_avg_ms, 0.0);
        assert_eq!(scenario.percentile_ms.p50, 0);
        assert_eq!(snap.transactions[0].response_time_avg_ms, 0.0);
        // Only the scenario and transaction rows: other parts of the snapshot
        // hold nulls on purpose (`report`, and `co_adjusted` without events).
        let value = serde_json::to_value(&snap).expect("serialize snapshot");
        for rows in ["scenarios", "transactions"] {
            let json = value[rows].to_string();
            assert!(!json.contains("null"), "{}: {}", rows, json);
        }
    }

    #[test]
    fn no_transaction_metrics_empties_only_transactions() {
        let mut metrics = empty_metrics();
        metrics.duration = 4;
        add_scenario_metrics(&mut metrics);
        let mut input = scenario_input(&metrics);
        input.no_transaction_metrics = true;
        let snap = build_dashboard_snapshot(input);
        assert!(snap.transactions.is_empty());
        assert!(snap.flags.transaction_metrics_disabled);
        assert!(!snap.flags.scenario_metrics_disabled);
        assert!(!snap.flags.metrics_disabled);
        assert_eq!(snap.scenarios.len(), 2);
    }

    #[test]
    fn no_scenario_metrics_empties_only_scenarios() {
        let mut metrics = empty_metrics();
        metrics.duration = 4;
        add_scenario_metrics(&mut metrics);
        let mut input = scenario_input(&metrics);
        input.no_scenario_metrics = true;
        let snap = build_dashboard_snapshot(input);
        assert!(snap.scenarios.is_empty());
        assert!(snap.flags.scenario_metrics_disabled);
        assert!(!snap.flags.transaction_metrics_disabled);
        assert!(!snap.flags.metrics_disabled);
        assert_eq!(snap.transactions.len(), 4);
    }

    /// Committed TypeScript declarations of the snapshot structs, compiled
    /// with the dashboard client (`src/dashboard/static/tsconfig.json`).
    const DASHBOARD_TYPES_PATH: &str = "src/dashboard/static/snapshot.d.ts";

    /// Set to rewrite [`DASHBOARD_TYPES_PATH`] instead of comparing against it.
    const UPDATE_DASHBOARD_TYPES_ENV: &str = "GOOSE_UPDATE_DASHBOARD_TYPES";

    /// TypeScript declarations for every struct in the snapshot, generated by
    /// `ts-rs`. They are global `type` aliases, so every client module in
    /// `src/dashboard/static/src/` uses them without an import. Every `u64`
    /// is emitted as `number`, the type `JSON.parse` yields, rather than
    /// `ts-rs`'s default `bigint`.
    fn dashboard_types_ts() -> String {
        use std::any::TypeId;
        use ts_rs::{TypeVisitor, TS};

        /// Collects the declaration of every struct reachable from the
        /// snapshot, so a new nested struct cannot be left out of the file.
        struct Declarations {
            cfg: ts_rs::Config,
            seen: Vec<TypeId>,
            decls: Vec<String>,
        }
        impl TypeVisitor for Declarations {
            fn visit<T: TS + 'static + ?Sized>(&mut self) {
                // Primitives and std containers have no output path and no
                // declaration of their own.
                if T::output_path().is_none() || self.seen.contains(&TypeId::of::<T>()) {
                    return;
                }
                self.seen.push(TypeId::of::<T>());
                self.decls.push(T::decl(&self.cfg));
                T::visit_dependencies(self);
            }
        }

        let mut declarations = Declarations {
            cfg: ts_rs::Config::new().with_large_int("number"),
            seen: Vec::new(),
            decls: Vec::new(),
        };
        declarations.visit::<DashboardSnapshot>();
        declarations.visit::<RequestSeries>();
        declarations.visit::<WholeRunLines>();
        // The derive's visiting order is not stable from one build to the
        // next; sort by type name so the file is.
        declarations.decls.sort();
        let mut out = format!(
            "// Generated from src/metrics/dashboard_snapshot.rs by the unit test\n\
             // `dashboard_types_match_rust`. Do not edit. To regenerate, run:\n\
             //   {UPDATE_DASHBOARD_TYPES_ENV}=1 cargo test --lib dashboard_types_match_rust\n\
             \n\
             /** The only `DashboardSnapshot.version` this client accepts. */\n\
             type DashboardSnapshotVersion = {SNAPSHOT_VERSION};\n"
        );
        for decl in declarations.decls {
            out.push('\n');
            // `ts-rs` leaves a space after the comma ahead of a doc comment.
            for line in decl.lines() {
                out.push_str(line.trim_end());
                out.push('\n');
            }
        }
        out
    }

    #[test]
    fn dashboard_types_match_rust() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(DASHBOARD_TYPES_PATH);
        let generated = dashboard_types_ts();
        if std::env::var_os(UPDATE_DASHBOARD_TYPES_ENV).is_some() {
            // Never let a stray variable turn the CI check into a rewrite.
            assert!(
                std::env::var_os("CI").is_none(),
                "{} must not be set in CI",
                UPDATE_DASHBOARD_TYPES_ENV
            );
            std::fs::write(&path, &generated).expect("write dashboard types");
            return;
        }
        let committed = std::fs::read_to_string(&path).expect("read dashboard types");
        assert!(
            committed == generated,
            "{} does not match the snapshot structs. Regenerate it with \
             `{}=1 cargo test --lib dashboard_types_match_rust`, then type check \
             the client (`npm run check` in src/dashboard/static).\n--- generated ---\n{}",
            DASHBOARD_TYPES_PATH,
            UPDATE_DASHBOARD_TYPES_ENV,
            generated
        );
    }

    #[test]
    fn snapshot_json_comes_from_plain_derives() {
        // snapshot.d.ts describes the JSON only while serde's derive writes it
        // from the fields as declared. ts-rs does not model attributes such as
        // `serialize_with`, and cannot see a hand-written `impl Serialize`, so
        // either could change the JSON without changing the declarations.
        // `serde(` also catches one inside `cfg_attr`. Two exceptions:
        // `serde(skip)`, as ts-rs drops a skipped field too, which
        // `dashboard_types_match_rust` checks; and an `Option` left out when
        // `None`, which ts-rs writes as an optional field, `field?: T`, the
        // JSON exactly, when the field also carries `ts(optional)`, checked
        // below.
        let source = include_str!("dashboard_snapshot.rs");
        const LEFT_OUT: &str = "#[serde(skip_serializing_if = \"Option::is_none\")]";
        let structs = source.split("\nmod tests {").next().expect("source");
        let lines: Vec<&str> = structs.lines().collect();
        for (at, line) in lines.iter().enumerate() {
            if line.trim() == LEFT_OUT {
                assert_eq!(
                    lines.get(at + 1).map(|next| next.trim()),
                    Some("#[cfg_attr(test, ts(optional))]"),
                    "a field left out when None must be optional in the types"
                );
            }
        }
        let structs = structs.replace("#[serde(skip)]", "").replace(LEFT_OUT, "");
        for pattern in ["serde(", "impl Serialize", "impl serde::Serialize"] {
            assert!(
                !structs.contains(pattern),
                "`{}` in dashboard_snapshot.rs: snapshot.d.ts may no longer \
                 match the JSON; check the generated types by hand",
                pattern
            );
        }
    }
}
