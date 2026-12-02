//! Functions and structures related to configuring a Goose load test.
//!
//! Goose can be configured at run time by passing in the options and flags defined by
//! the [`GooseConfiguration`] structure.
//!
//! Goose can be configured programmatically with [`GooseDefaultType::set_default`].

use clap::builder::{PossibleValue, PossibleValuesParser, TypedValueParser};
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::Args;
use serde::{Deserialize, Serialize};
use simplelog::*;
use std::io::Write;
use std::path::PathBuf;
use std::str::FromStr;

use crate::logger::{GooseLogFile, GooseLogFormat};
use crate::metrics::GooseCoordinatedOmissionMitigation;
use crate::test_plan::TestPlan;
use crate::util;
use crate::{GooseAttack, GooseError};

/// The value an output field of [`GooseConfiguration`] holds when its flag is given
/// without a path, such as a bare `--report-file`: Goose then writes that file into the
/// run's folder. A command line can't hold a NUL, so no path a user types is taken for
/// it, and `""` keeps its meaning of no file. Set it in code to ask for the same.
pub const RUN_FOLDER: &str = "\0";

/// The gzip level when neither `--compress` nor [`GooseDefault::Compress`] sets one.
const DEFAULT_COMPRESSION_LEVEL: u32 = 6;

/// The value `--compress` takes when it is given without a level:
/// [`DEFAULT_COMPRESSION_LEVEL`] as text.
const DEFAULT_COMPRESSION_ARG: &str = match DEFAULT_COMPRESSION_LEVEL {
    1 => "1",
    2 => "2",
    3 => "3",
    4 => "4",
    5 => "5",
    6 => "6",
    7 => "7",
    8 => "8",
    9 => "9",
    _ => panic!("the default gzip level is 1 to 9"),
};

/// The address the dashboard listens on when neither `--dashboard-host` nor
/// [`GooseDefault::DashboardHost`] sets one.
pub(crate) const DEFAULT_DASHBOARD_HOST: &str = "127.0.0.1";

/// The port the dashboard listens on when neither `--dashboard-port` nor
/// [`GooseDefault::DashboardPort`] sets one.
const DEFAULT_DASHBOARD_PORT: u16 = 5118;

/// The most dashboard pages that may follow the live stream at once when neither
/// `--dashboard-max-clients` nor [`GooseDefault::DashboardMaxClients`] sets it.
const DEFAULT_DASHBOARD_MAX_CLIENTS: u32 = 32;

/// The address a Controller listens on when neither its `--telnet-host`,
/// `--websocket-host` or `--mcp-host` option nor its [`GooseDefault`] sets one.
const DEFAULT_CONTROLLER_HOST: &str = "127.0.0.1";

/// The port the telnet Controller listens on when neither `--telnet-port` nor
/// [`GooseDefault::TelnetPort`] sets one.
const DEFAULT_TELNET_PORT: u16 = 5116;

/// The port the WebSocket Controller listens on when neither `--websocket-port` nor
/// [`GooseDefault::WebSocketPort`] sets one.
const DEFAULT_WEBSOCKET_PORT: u16 = 5117;

/// The port the MCP Controller listens on when neither `--mcp-port` nor
/// [`GooseDefault::McpPort`] sets one.
const DEFAULT_MCP_PORT: u16 = 5119;

/// The environment variable the MCP Controller's token is read from when
/// `--mcp-token` is not given.
const MCP_TOKEN_ENV: &str = "GOOSE_MCP_TOKEN";

/// The request timeout, in milliseconds, when neither `--timeout` nor
/// [`GooseDefault::Timeout`] sets one.
const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 60_000;

/// The PDF scale factor when neither `--pdf-scale` nor [`GooseDefault::PdfScale`] sets one.
#[cfg(feature = "pdf-reports")]
const DEFAULT_PDF_SCALE: f64 = 0.8;

/// The PDF generation timeout, in seconds, when neither `--pdf-timeout` nor
/// [`GooseDefault::PdfTimeout`] sets one.
#[cfg(feature = "pdf-reports")]
const DEFAULT_PDF_TIMEOUT: u64 = 60;

/// Runtime options available when launching a Goose load test.
///
/// Custom defaults can be programmatically set for most of these options using
/// [`GooseDefault`] with [`GooseDefaultType::set_default`].
///
/// [Help is generated for all of these options](https://www.goose.rs/getting-started/runtime-options.html)
/// by passing `-h` (a summary) or `--help` (the full reference) to an application built
/// with the Goose Library.
///
/// Goose leverages [`clap`](https://docs.rs/clap/) to derive that help from the structure
/// below: the first paragraph of each field's documentation is its `-h` summary, and the
/// whole is its `--help` text. Build a configuration with
/// [`GooseConfiguration::parse_args_default_or_exit`] or
/// [`GooseConfiguration::parse_args_default`], or with clap's own [`clap::Parser`]
/// methods such as `try_parse_from`, which parse the same command line.
///
/// Each option that takes a value is an `Option`, a `Vec` or a count: `None` means the
/// option was not given, so any value a user types, `0` and `""` among them, is kept.
/// When the load test starts, Goose resolves each `None` against any [`GooseDefault`]
/// before falling back to its built in default.
#[derive(Args, Clone, Default, Serialize, Deserialize)]
pub struct GooseConfiguration {
    /// Target host, such as http://10.21.32.33
    ///
    /// The scheme, host and optional port each request's path is joined to. It overrides a
    /// host set with Scenario::set_host or GooseDefault::Host, and is required unless one
    /// of those gives every scenario a host. A request with a full URL ignores it.
    ///
    /// Example: -H http://localhost:8080. Set in code with GooseDefault::Host.
    #[arg(help_heading = "Load test", short = 'H', long, value_name = "URL")]
    pub host: Option<String>,
    /// Concurrent users [default: one per CPU]
    ///
    /// How many users to start. Without it, Goose starts one user for each CPU available
    /// to it. At least 1, and at least 2 with --increase-time or --decrease-time. Not
    /// allowed with --test-plan, which sets its own user counts.
    ///
    /// Example: -u 100. Set in code with GooseDefault::Users.
    #[arg(help_heading = "Load test", short = 'u', long, value_name = "N")]
    pub users: Option<usize>,
    /// Users started per second [default: 1]
    ///
    /// How fast to start users. A decimal is allowed: 0.5 starts one user every two
    /// seconds. The slowest rate is one user a day. Not allowed with --increase-time or
    /// --test-plan.
    ///
    /// Example: -r 10. Set in code with GooseDefault::IncreaseRate.
    #[arg(help_heading = "Load test", short = 'r', long, value_name = "RATE")]
    pub increase_rate: Option<String>,
    /// Time to start all users, such as 30s
    ///
    /// Starts the users evenly over this time, in place of --increase-rate. TIME is a whole
    /// number of seconds, or hours, minutes and seconds in that order, such as 1h30m or
    /// 2m30s. Needs at least 2 users. Not allowed with --increase-rate or --test-plan.
    ///
    /// Example: -s 2m. Set in code with GooseDefault::IncreaseTime, in seconds.
    #[arg(help_heading = "Load test", short = 's', long, value_name = "TIME")]
    pub increase_time: Option<String>,
    /// Run this long after all users start
    ///
    /// How long to keep every user running once all have started; starting and stopping
    /// them takes extra time. Without it, the load test runs until it is stopped, or until
    /// --iterations completes. TIME is as for --increase-time. When it ends, users stop as
    /// --decrease-rate or --decrease-time set, otherwise all at once. Not allowed with
    /// --iterations or --test-plan.
    ///
    /// Example: -t 20m. Set in code with GooseDefault::RunTime, in seconds.
    #[arg(help_heading = "Load test", short = 't', long, value_name = "TIME")]
    pub run_time: Option<String>,
    /// Users stopped per second
    ///
    /// How fast to stop users at the end of the load test. A decimal is allowed, as for
    /// --increase-rate. Without it or --decrease-time, every user stops at once. Not
    /// allowed with --decrease-time, --iterations or --test-plan.
    ///
    /// Example: --decrease-rate 5. Set in code with GooseDefault::DecreaseRate.
    #[arg(help_heading = "Load test", long, value_name = "RATE")]
    pub decrease_rate: Option<String>,
    /// Time to stop all users, such as 30s
    ///
    /// Stops the users evenly over this time at the end of the load test, in place of
    /// --decrease-rate. TIME is as for --increase-time. Needs at least 2 users. Not allowed
    /// with --decrease-rate, --iterations or --test-plan.
    ///
    /// Example: --decrease-time 1m. Set in code with GooseDefault::DecreaseTime, in seconds.
    #[arg(help_heading = "Load test", long, value_name = "TIME")]
    pub decrease_time: Option<String>,
    /// Each user runs its scenario N times
    ///
    /// Each user stops after running its scenario N times, and the load test ends once
    /// every user has stopped. 0, the default, means no limit. Not allowed with
    /// --run-time, --decrease-rate, --decrease-time, --test-plan or --no-reset-metrics.
    ///
    /// Example: --iterations 5. Set in code with GooseDefault::Iterations.
    #[arg(help_heading = "Load test", long, value_name = "N")]
    pub iterations: Option<usize>,
    /// Load shape, such as "10,60s;0,30s"
    ///
    /// Steps separated by semicolons, each a number of users and the time to reach it:
    /// "10,60s;0,30s" starts 10 users over 60 seconds, then stops them over 30 seconds. A
    /// step that keeps the number of users holds them for its time. TIME is as for
    /// --increase-time. Not allowed with --users, --increase-rate, --increase-time,
    /// --decrease-rate, --decrease-time, --run-time, --iterations or --no-reset-metrics.
    ///
    /// Example: --test-plan "10,1m;10,5m;0,30s". Set in code with GooseDefault::TestPlan.
    #[arg(help_heading = "Load test", long, value_name = "PLAN")]
    pub(crate) test_plan: Option<TestPlan>,
    /// Only run the named scenarios
    ///
    /// A comma separated list of scenario machine names, as --scenarios-list prints them.
    /// Matching ignores case, and * matches any run of characters. Without it, every
    /// scenario runs.
    ///
    /// Example: --scenarios "checkout,browse*". Set in code with GooseDefault::Scenarios.
    #[arg(
        help_heading = "Load test",
        long,
        value_name = "LIST",
        value_parser = scenarios_parser
    )]
    pub scenarios: Option<Scenarios>,
    /// Cap total requests per second
    ///
    /// The most requests per second all users together may make. 0, the default, means no
    /// cap.
    ///
    /// Example: --throttle-requests 100. Set in code with GooseDefault::ThrottleRequests.
    #[arg(help_heading = "Load test", long, value_name = "N")]
    pub throttle_requests: Option<usize>,

    /// Print the Goose library version
    ///
    /// Prints the name and version of the Goose library the load test was built with, then
    /// exits.
    #[arg(help_heading = "Information", short = 'V', long)]
    pub version: bool,
    /// List scenarios and their transactions
    ///
    /// Prints each scenario and its transactions, with their weights, then exits without
    /// load testing.
    #[arg(help_heading = "Information", short = 'l', long)]
    pub list: bool,
    /// List scenario names, then exit
    ///
    /// Prints the machine name of each scenario, which --scenarios matches, and its full
    /// name, then exits without load testing.
    #[arg(help_heading = "Information", long)]
    pub scenarios_list: bool,

    /// More console output (-v, -vv)
    ///
    /// The console shows info messages by default. -v adds debug messages and -vv adds
    /// trace messages. Not allowed with --quiet.
    ///
    /// Example: -vv. Set in code with GooseDefault::Verbose.
    #[arg(
        help_heading = "Console and Goose log",
        short = 'v',
        long,
        action = clap::ArgAction::Count
    )]
    pub verbose: u8,
    /// Less console output, warnings only
    ///
    /// The console shows only warnings and errors, leaving out info messages; -qq is the
    /// same as -q. Not allowed with --verbose.
    ///
    /// Example: -q. Set in code with GooseDefault::Quiet.
    #[arg(
        help_heading = "Console and Goose log",
        short = 'q',
        long,
        action = clap::ArgAction::Count
    )]
    pub quiet: u8,
    /// The Goose log file `--goose-log` names. Holds [`RUN_FOLDER`] when the flag is given
    /// without a path.
    #[arg(
        help_heading = "Console and Goose log",
        short = 'G',
        long,
        value_name = "FILE",
        num_args = 0..=1,
        default_missing_value = RUN_FOLDER,
        help = "Write the Goose log to FILE",
        long_help = "Write the Goose log to FILE\n\n\
            Writes Goose's own log messages to FILE, at the detail --log-level sets. \
            Without FILE, writes goose.log into the run's folder. Without the option, \
            there is no Goose log.\n\n\
            Example: -G goose.log. Set in code with GooseDefault::GooseLog."
    )]
    pub goose_log: Option<String>,
    /// More Goose log detail (-g, -gg)
    ///
    /// The Goose log that --goose-log writes holds warnings and errors by default. -g adds
    /// info messages, -gg debug messages and -ggg trace messages.
    ///
    /// Example: -G goose.log -gg. Set in code with GooseDefault::LogLevel.
    #[arg(
        help_heading = "Console and Goose log",
        short = 'g',
        long,
        action = clap::ArgAction::Count
    )]
    pub log_level: u8,
    /// Print running metrics every N seconds
    ///
    /// Prints the metrics so far to the console every N seconds while the load test runs.
    /// Without it, metrics are printed only at the end.
    ///
    /// Example: --running-metrics 30. Set in code with GooseDefault::RunningMetrics.
    #[arg(help_heading = "Console and Goose log", long, value_name = "N")]
    pub running_metrics: Option<usize>,
    /// Don't print metrics at the end
    ///
    /// Leaves the metrics out of the console when the load test ends. Reports are still
    /// written.
    ///
    /// Set in code with GooseDefault::NoPrintMetrics.
    #[arg(help_heading = "Console and Goose log", long)]
    pub no_print_metrics: bool,
    /// Don't collect the error summary
    ///
    /// Leaves the summary of errors out of the metrics, on the console and in reports. The
    /// error log, --error-log, is still written.
    ///
    /// Set in code with GooseDefault::NoErrorSummary.
    #[arg(help_heading = "Console and Goose log", long)]
    pub no_error_summary: bool,

    /// The reports `--report-file` names, in the order given. An entry is [`RUN_FOLDER`]
    /// for each `--report-file` given without a path.
    #[arg(
        help_heading = "Reports",
        long,
        value_name = "FILE",
        num_args = 0..=1,
        default_missing_value = RUN_FOLDER,
        help = "Write a report; repeatable",
        long_help = "Write a report; repeatable\n\n\
            Writes a report of the load test to FILE when it ends. The extension picks \
            the type: .html or .htm, .md, .json, or .pdf with the pdf-reports feature. \
            Without FILE, writes report.json and report.html into the run's folder. \
            Repeat the option to write several. Not allowed with --no-metrics.\n\n\
            Example: --report-file report.html --report-file report.json. Set in code \
            with GooseDefault::ReportFile."
    )]
    pub report_file: Vec<String>,
    /// The run's folder `--output-dir` names, where output flags given without a
    /// path and the dashboard's Save report write; `None` names
    /// `goose-runs/<start time>`.
    #[arg(
        help_heading = "Reports",
        long,
        value_name = "DIR",
        help = "Run folder, or goose-runs/<start time>",
        long_help = "Run folder, or goose-runs/<start time>\n\n\
            Sets the run's folder for output flags given without a path. Goose creates it \
            as the run starts, and removes it at the end of a run that wrote nothing into \
            it. When the folder already holds files, the run uses DIR-2, DIR-3 and so on. \
            Needs an output flag given without a path, or --dashboard, which counts \
            except under --no-metrics.\n\n\
            Example: --output-dir goose-runs/nightly --report-file. Set in code with \
            GooseDefault::OutputDir."
    )]
    pub output_dir: Option<String>,
    /// Keep only the newest N saved runs
    ///
    /// After Goose saves a run, deletes older saved runs in its parent folder: goose-runs,
    /// or the folder --output-dir sits in, which is the current folder for a bare name such
    /// as --output-dir nightly. N counts every saved run there, not only runs of this test. Unset or 0 keeps every run. Only
    /// the reports and logs that dashboard Delete removes are deleted; other files stay.
    /// Needs a bare --report-file or --dashboard, without --no-metrics.
    ///
    /// Example: --keep-runs 10. Set in code with GooseDefault::KeepRuns.
    #[arg(help_heading = "Reports", long, value_name = "N")]
    pub keep_runs: Option<usize>,
    /// Gzip files in the run's folder, 1 to 9
    ///
    /// Gzips every file Goose writes into the run's folder, each named with .gz added. A
    /// path given to an output flag keeps exactly that name; a name that ends in .gz is
    /// gzipped without this option. LEVEL is 1 (fastest) to 9 (smallest), default 6, for
    /// every gzipped file.
    ///
    /// Example: --report-file -R --compress 9. Set in code with GooseDefault::Compress.
    #[arg(
        help_heading = "Reports",
        long,
        value_name = "LEVEL",
        num_args = 0..=1,
        default_missing_value = DEFAULT_COMPRESSION_ARG,
        value_parser = clap::value_parser!(u32).range(1..=9)
    )]
    pub compress: Option<u32>,
    /// Label the run in its reports
    ///
    /// Stores TEXT in the JSON report and shows it at the top of the HTML and Markdown
    /// reports and in the dashboard. Needs --report-file, --pdf-print-html or --dashboard.
    ///
    /// Example: --notes "baseline before cache change". Set in code with
    /// GooseDefault::Notes.
    #[arg(help_heading = "Reports", long, value_name = "TEXT")]
    pub notes: Option<String>,
    /// Add graph data to the JSON report
    ///
    /// Adds the per second data behind the HTML report's graphs to the JSON report, so
    /// a report rendered from it with --render-report has its graphs. Needs --report-file or
    /// --dashboard.
    ///
    /// Set in code with GooseDefault::ReportGraphData.
    #[arg(help_heading = "Reports", long)]
    pub report_graph_data: bool,
    /// Write reports from a JSON report, exit
    ///
    /// Writes the reports named by --report-file paths from FILE, a JSON report, then exits
    /// without running a load test.
    ///
    /// Example: --render-report report.json --report-file report.html.
    #[arg(help_heading = "Reports", long, value_name = "FILE")]
    pub render_report: Option<String>,
    /// Compare against an earlier run
    ///
    /// PATH is a JSON report, plain or gzipped, or a folder that holds report.json or
    /// report.json.gz. Every report then
    /// shows how each metric changed from that run.
    ///
    /// Example: --baseline-file baseline.json. Set in code with GooseDefault::BaselineFile.
    #[arg(help_heading = "Reports", long, value_name = "PATH")]
    pub baseline_file: Option<String>,
    /// Graph only totals in reports
    ///
    /// Report graphs show a line for the total and, by default, one more for each request,
    /// transaction or scenario. This leaves out the extra lines. Needs --report-file,
    /// --pdf-print-html or --dashboard.
    ///
    /// Set in code with GooseDefault::NoGranularData.
    #[arg(help_heading = "Reports", long)]
    pub no_granular_report: bool,
    /// Write print-ready HTML for PDF
    ///
    /// Writes the HTML report, laid out for printing, to FILE, to turn into a PDF in any
    /// browser. Needs neither Chrome nor the pdf-reports feature. Not allowed with
    /// --no-metrics.
    ///
    /// Example: --pdf-print-html report-print.html.
    #[arg(help_heading = "Reports", long, value_name = "FILE")]
    pub pdf_print_html: Option<String>,
    /// PDF scale, 0.1 to 2.0 [default: 0.8]
    ///
    /// How much Chrome scales the pages of a .pdf --report-file. Only with the pdf-reports
    /// feature.
    ///
    /// Example: --pdf-scale 1.2. Set in code with GooseDefault::PdfScale.
    #[cfg(feature = "pdf-reports")]
    #[arg(help_heading = "Reports", long, value_name = "SCALE")]
    pub pdf_scale: Option<f64>,
    /// PDF timeout, 10 to 600 s [default: 60]
    ///
    /// Seconds to wait for Chrome to start and to render a .pdf --report-file. Only with
    /// the pdf-reports feature.
    ///
    /// Example: --pdf-timeout 120. Set in code with GooseDefault::PdfTimeout.
    #[cfg(feature = "pdf-reports")]
    #[arg(help_heading = "Reports", long, value_name = "SECS")]
    pub pdf_timeout: Option<u64>,

    /// Keep metrics from the ramp up
    ///
    /// By default, Goose resets the metrics once every user has started, so they cover
    /// only the full load. This keeps what was gathered while users were starting. Not
    /// allowed with --test-plan or --iterations.
    ///
    /// Set in code with GooseDefault::NoResetMetrics.
    #[arg(help_heading = "Metrics", long)]
    pub no_reset_metrics: bool,
    /// Don't collect any metrics
    ///
    /// Turns off every metric, and with them every report. Not allowed with
    /// --report-file, --request-log, --transaction-log, --scenario-log, --error-log or
    /// --co-mitigation.
    ///
    /// Set in code with GooseDefault::NoMetrics.
    #[arg(help_heading = "Metrics", long)]
    pub no_metrics: bool,
    /// Don't collect transaction metrics
    ///
    /// Leaves out the metrics for each transaction, keeping those for requests and
    /// scenarios.
    ///
    /// Set in code with GooseDefault::NoTransactionMetrics.
    #[arg(help_heading = "Metrics", long)]
    pub no_transaction_metrics: bool,
    /// Don't collect scenario metrics
    ///
    /// Leaves out the metrics for each scenario, keeping those for requests and
    /// transactions.
    ///
    /// Set in code with GooseDefault::NoScenarioMetrics.
    #[arg(help_heading = "Metrics", long)]
    pub no_scenario_metrics: bool,
    /// Don't collect status code metrics
    ///
    /// Leaves out the count of each HTTP status code.
    ///
    /// Set in code with GooseDefault::NoStatusCodes.
    #[arg(help_heading = "Metrics", long)]
    pub no_status_codes: bool,
    /// Coordinated omission mitigation
    ///
    /// Experimental. While the server stalls, users send fewer requests, so the stall is
    /// under counted. Mitigation backfills the requests each user would have sent at its
    /// usual cadence. MODE is average, maximum or minimum, the cadence to backfill at, or
    /// disabled, the default. Not allowed with --no-metrics.
    ///
    /// Example: --co-mitigation average. Set in code with
    /// GooseDefault::CoordinatedOmissionMitigation.
    #[arg(
        help_heading = "Metrics",
        long,
        value_name = "MODE",
        value_parser = co_mitigation_parser(),
        ignore_case = true,
        hide_possible_values = true
    )]
    pub co_mitigation: Option<GooseCoordinatedOmissionMitigation>,
    /// The `--threshold` rules, in the order given.
    #[arg(
        help_heading = "Metrics",
        long,
        value_name = "RULE",
        help = "Pass/fail rule, such as p95<500ms",
        long_help = "Pass/fail rule, such as p95<500ms\n\n\
            RULE is <metric><op><value>, with an optional \" for <request>\". The metric is \
            pNN with optional decimals (a response time percentile, such as p95 or p99.9), \
            avg, max, error-rate (failed requests as a percent of all) or rps (requests per \
            second while the run holds its users steady, in Maintain). The op is <, <=, > or \
            >=. A time takes us, ms or s, a bare number being ms; an error-rate takes an \
            optional %. A rule ending \
            \" for <request>\", named as the HTML or Markdown report names it, judges only \
            that request, as in \"p99<2s for GET /checkout\"; the console cuts long names \
            short. Without it, the rule judges all requests together. A rule that can never \
            pass is refused. A failing rule stops the run, unless --no-threshold-abort is \
            set, and always fails it: execute() returns GooseError::ThresholdsFailed, so a \
            main that passes it up with ? exits nonzero. Repeat the option for \
            several rules; they replace any set in code. Not allowed with --no-metrics.\n\n\
            Example: --threshold \"p95<500ms\" --threshold \"error-rate<1%\". Set in code \
            with GooseDefault::Threshold, once for each rule."
    )]
    pub threshold: Vec<String>,
    /// Judge thresholds only at the end
    ///
    /// By default, Goose checks every --threshold once a second from when the run first
    /// enters Maintain, and stops the run when one fails. With this set, Goose judges
    /// them only when the run ends, and a failing rule still fails the run. An rps rule
    /// counts only the time spent holding users steady, as it does without this.
    ///
    /// Set in code with GooseDefault::NoThresholdAbort.
    #[arg(help_heading = "Metrics", long)]
    pub no_threshold_abort: bool,
    /// Wait before thresholds can stop the run
    ///
    /// Checking starts when the run first enters Maintain, holding its users steady,
    /// and this waits TIME more before the first check, to let a cold cache warm up.
    /// TIME is as for --run-time; the default is 0. It never changes the judgement at
    /// the end of the run. Needs --threshold, and not allowed with --no-threshold-abort.
    ///
    /// Example: --threshold-abort-delay 30s. Set in code with
    /// GooseDefault::ThresholdAbortDelay, in seconds.
    #[arg(help_heading = "Metrics", long, value_name = "TIME")]
    pub threshold_abort_delay: Option<String>,
    /// The `--threshold` rules, or the [`GooseDefault::Threshold`] rules when none is
    /// given, as `configure` parses them.
    #[arg(skip)]
    #[serde(skip)]
    pub(crate) thresholds: Vec<crate::threshold::Threshold>,

    /// The request log file `--request-log` names. Holds [`RUN_FOLDER`] when the flag is
    /// given without a path.
    #[arg(
        help_heading = "Logs",
        short = 'R',
        long,
        value_name = "FILE",
        num_args = 0..=1,
        default_missing_value = RUN_FOLDER,
        help = "Log every request to FILE",
        long_help = "Log every request to FILE\n\n\
            Writes a line for each request, in --request-format. Without FILE, writes \
            requests.json, .csv or .log, as --request-format sets, into the run's \
            folder. Not allowed with --no-metrics.\n\n\
            Example: -R requests.log. Set in code with GooseDefault::RequestLog."
    )]
    pub request_log: Option<String>,
    /// Request log format
    ///
    /// FMT is json, the default, csv, raw or pretty.
    ///
    /// Example: --request-format csv. Set in code with GooseDefault::RequestFormat.
    #[arg(
        help_heading = "Logs",
        long,
        value_name = "FMT",
        value_parser = log_format_parser(),
        ignore_case = true,
        hide_possible_values = true
    )]
    pub request_format: Option<GooseLogFormat>,
    /// Add request bodies to the request log
    ///
    /// Includes the body of each request in --request-log.
    ///
    /// Set in code with GooseDefault::RequestBody.
    #[arg(help_heading = "Logs", long)]
    pub request_body: bool,
    /// The transaction log file `--transaction-log` names. Holds [`RUN_FOLDER`] when the
    /// flag is given without a path.
    #[arg(
        help_heading = "Logs",
        short = 'T',
        long,
        value_name = "FILE",
        num_args = 0..=1,
        default_missing_value = RUN_FOLDER,
        help = "Log every transaction to FILE",
        long_help = "Log every transaction to FILE\n\n\
            Writes a line for each transaction, in --transaction-format. Without FILE, \
            writes transactions.json, .csv or .log, as --transaction-format sets, into \
            the run's folder. Not allowed with --no-metrics.\n\n\
            Example: -T transactions.log. Set in code with GooseDefault::TransactionLog."
    )]
    pub transaction_log: Option<String>,
    /// Transaction log format
    ///
    /// FMT is json, the default, csv, raw or pretty.
    ///
    /// Example: --transaction-format csv. Set in code with GooseDefault::TransactionFormat.
    #[arg(
        help_heading = "Logs",
        long,
        value_name = "FMT",
        value_parser = log_format_parser(),
        ignore_case = true,
        hide_possible_values = true
    )]
    pub transaction_format: Option<GooseLogFormat>,
    /// The scenario log file `--scenario-log` names. Holds [`RUN_FOLDER`] when the flag is
    /// given without a path.
    #[arg(
        help_heading = "Logs",
        short = 'S',
        long,
        value_name = "FILE",
        num_args = 0..=1,
        default_missing_value = RUN_FOLDER,
        help = "Log every scenario to FILE",
        long_help = "Log every scenario to FILE\n\n\
            Writes a line for each run of a scenario, in --scenario-format. Without \
            FILE, writes scenarios.json, .csv or .log, as --scenario-format sets, into \
            the run's folder. Not allowed with --no-metrics.\n\n\
            Example: -S scenarios.log. Set in code with GooseDefault::ScenarioLog."
    )]
    pub scenario_log: Option<String>,
    /// Scenario log format
    ///
    /// FMT is json, the default, csv, raw or pretty.
    ///
    /// Example: --scenario-format csv. Set in code with GooseDefault::ScenarioFormat.
    #[arg(
        help_heading = "Logs",
        long,
        value_name = "FMT",
        value_parser = log_format_parser(),
        ignore_case = true,
        hide_possible_values = true
    )]
    pub scenario_format: Option<GooseLogFormat>,
    /// The error log file `--error-log` names. Holds [`RUN_FOLDER`] when the flag is given
    /// without a path.
    #[arg(
        help_heading = "Logs",
        short = 'E',
        long,
        value_name = "FILE",
        num_args = 0..=1,
        default_missing_value = RUN_FOLDER,
        help = "Log every error to FILE",
        long_help = "Log every error to FILE\n\n\
            Writes a line for each failed request, in --error-format. Without FILE, \
            writes errors.json, .csv or .log, as --error-format sets, into the run's \
            folder. Not allowed with --no-metrics.\n\n\
            Example: -E errors.log. Set in code with GooseDefault::ErrorLog."
    )]
    pub error_log: Option<String>,
    /// Error log format
    ///
    /// FMT is json, the default, csv, raw or pretty.
    ///
    /// Example: --error-format csv. Set in code with GooseDefault::ErrorFormat.
    #[arg(
        help_heading = "Logs",
        long,
        value_name = "FMT",
        value_parser = log_format_parser(),
        ignore_case = true,
        hide_possible_values = true
    )]
    pub error_format: Option<GooseLogFormat>,
    /// The debug log file `--debug-log` names. Holds [`RUN_FOLDER`] when the flag is given
    /// without a path.
    #[arg(
        help_heading = "Logs",
        short = 'D',
        long,
        value_name = "FILE",
        num_args = 0..=1,
        default_missing_value = RUN_FOLDER,
        help = "Write the debug log to FILE",
        long_help = "Write the debug log to FILE\n\n\
            Writes what the load test logs with GooseUser::log_debug and \
            GooseUser::set_failure, with response bodies unless --no-debug-body, in \
            --debug-format. Without FILE, writes debug.json, .csv or .log, as \
            --debug-format sets, into the run's folder.\n\n\
            Example: -D debug.log. Set in code with GooseDefault::DebugLog."
    )]
    pub debug_log: Option<String>,
    /// Debug log format
    ///
    /// FMT is json, the default, csv, raw or pretty.
    ///
    /// Example: --debug-format pretty. Set in code with GooseDefault::DebugFormat.
    #[arg(
        help_heading = "Logs",
        long,
        value_name = "FMT",
        value_parser = log_format_parser(),
        ignore_case = true,
        hide_possible_values = true
    )]
    pub debug_format: Option<GooseLogFormat>,
    /// Leave response bodies out of debug log
    ///
    /// Writes --debug-log without response bodies, which keeps it small.
    ///
    /// Set in code with GooseDefault::NoDebugBody.
    #[arg(help_heading = "Logs", long)]
    pub no_debug_body: bool,

    /// Serve the live web dashboard
    ///
    /// Serves a page that charts the load test as it runs, on 127.0.0.1 port 5118 unless
    /// --dashboard-host or --dashboard-port say otherwise. Needs the dashboard feature,
    /// one of Goose's default features.
    ///
    /// Set in code with GooseDefault::Dashboard.
    #[arg(help_heading = "Dashboard", long)]
    pub dashboard: bool,
    /// Bind host [default: 127.0.0.1]
    ///
    /// The address the dashboard listens on, with --dashboard. An address that is not a
    /// loopback address needs --dashboard-auth-token or --dashboard-no-auth.
    ///
    /// Example: --dashboard-host 0.0.0.0. Set in code with GooseDefault::DashboardHost.
    #[arg(help_heading = "Dashboard", long, value_name = "HOST")]
    pub dashboard_host: Option<String>,
    /// Bind port [default: 5118]
    ///
    /// The TCP port the dashboard listens on, with --dashboard. 0 picks a free port, which
    /// the log shows.
    ///
    /// Example: --dashboard-port 8088. Set in code with GooseDefault::DashboardPort.
    #[arg(help_heading = "Dashboard", long, value_name = "PORT")]
    pub dashboard_port: Option<u16>,
    /// Auth token
    ///
    /// The token a dashboard client must send, as an Authorization: Bearer header or a
    /// token query parameter. Needed when --dashboard-host is not a loopback address, and
    /// with --dashboard-control, unless --dashboard-no-auth is set.
    ///
    /// Set in code with GooseDefault::DashboardAuthToken.
    #[arg(help_heading = "Dashboard", long, value_name = "TOKEN")]
    #[serde(serialize_with = "serialize_token")]
    pub dashboard_auth_token: Option<String>,
    /// Allow control from the dashboard
    ///
    /// Lets the dashboard start, stop and quit the load test and change its users. Needs
    /// --dashboard, and --dashboard-auth-token or --dashboard-no-auth.
    ///
    /// Set in code with GooseDefault::DashboardControl.
    #[arg(help_heading = "Dashboard", long)]
    pub dashboard_control: bool,
    /// Dashboard without a token
    ///
    /// Allow dashboard access and control without a token. Anyone who can reach the port
    /// can watch the test, and with --dashboard-control start, stop and redirect it; on
    /// anything but loopback Goose warns at startup. Needs --dashboard, and can't be used
    /// with --dashboard-auth-token.
    ///
    /// Set in code with GooseDefault::DashboardNoAuth.
    #[arg(help_heading = "Dashboard", long)]
    pub dashboard_no_auth: bool,
    /// Max live clients [default: 32]
    ///
    /// The most dashboard pages that may follow the live stream at once.
    ///
    /// Example: --dashboard-max-clients 4. Set in code with GooseDefault::DashboardMaxClients.
    #[arg(help_heading = "Dashboard", long, value_name = "N")]
    pub dashboard_max_clients: Option<u32>,
    /// Don't track per-second response times
    ///
    /// Leaves out the response time percentiles for each second behind the dashboard's
    /// response time heatmap, which saves memory. Also turns off the report's response
    /// time heatmap and the JSON report's percentiles_over_time_ms.
    ///
    /// Set in code with GooseDefault::NoPercentilesOverTime.
    #[arg(help_heading = "Dashboard", long)]
    pub no_percentiles_over_time: bool,

    /// Wait for a Controller to start the test
    ///
    /// Starts idle and waits for a start command from the telnet Controller, the WebSocket
    /// Controller with --websocket, or the dashboard with --dashboard-control. Needs one of
    /// them enabled.
    ///
    /// Set in code with GooseDefault::NoAutoStart.
    #[arg(help_heading = "Controllers", long)]
    pub no_autostart: bool,
    /// Disable the telnet Controller
    ///
    /// By default, Goose accepts Controller commands over telnet, on --telnet-host and
    /// --telnet-port.
    ///
    /// Set in code with GooseDefault::NoTelnet.
    #[arg(help_heading = "Controllers", long)]
    pub no_telnet: bool,
    /// Telnet host [default: 127.0.0.1]
    ///
    /// The address the telnet Controller listens on. It has no authentication: any other
    /// address, such as 0.0.0.0, prints a warning at startup, as anyone who can reach the
    /// port can start, stop and reconfigure the load test.
    ///
    /// Example: --telnet-host 0.0.0.0. Set in code with GooseDefault::TelnetHost.
    #[arg(help_heading = "Controllers", long, value_name = "HOST")]
    pub telnet_host: Option<String>,
    /// Telnet port [default: 5116]
    ///
    /// The TCP port the telnet Controller listens on.
    ///
    /// Example: --telnet-port 6116. Set in code with GooseDefault::TelnetPort.
    #[arg(help_heading = "Controllers", long, value_name = "PORT")]
    pub telnet_port: Option<u16>,
    /// Enable the WebSocket Controller
    ///
    /// Accepts Controller commands over WebSocket, on --websocket-host and
    /// --websocket-port. Off by default: the WebSocket Controller has no authentication
    /// and accepts a connection from any web page, so any browser that can reach the port
    /// can drive the test.
    ///
    /// Set in code with GooseDefault::WebSocket.
    #[arg(help_heading = "Controllers", long)]
    pub websocket: bool,
    /// Disable the WebSocket Controller
    ///
    /// The WebSocket Controller is off unless --websocket is given. Still accepted, with a
    /// warning, so command lines written for Goose 0.18 run; can't be used with
    /// --websocket.
    ///
    /// Set in code with GooseDefault::NoWebSocket.
    #[arg(help_heading = "Controllers", long, hide = true)]
    pub no_websocket: bool,
    /// WebSocket host [default: 127.0.0.1]
    ///
    /// The address the WebSocket Controller listens on, with --websocket. It has no
    /// authentication: any other address, such as 0.0.0.0, prints a warning at startup, as
    /// anyone who can reach the port can start, stop and reconfigure the load test.
    ///
    /// Example: --websocket-host 0.0.0.0. Set in code with GooseDefault::WebSocketHost.
    #[arg(help_heading = "Controllers", long, value_name = "HOST")]
    pub websocket_host: Option<String>,
    /// WebSocket port [default: 5117]
    ///
    /// The TCP port the WebSocket Controller listens on, with --websocket.
    ///
    /// Example: --websocket-port 6117. Set in code with GooseDefault::WebSocketPort.
    #[arg(help_heading = "Controllers", long, value_name = "PORT")]
    pub websocket_port: Option<u16>,
    /// Enable the MCP Controller
    ///
    /// Serves the Controller commands as Model Context Protocol tools, for AI agents, over
    /// Streamable HTTP at /mcp on --mcp-host and --mcp-port. Off by default, and only in
    /// a Goose built with the mcp feature.
    ///
    /// Set in code with GooseDefault::Mcp.
    #[arg(help_heading = "Controllers", long)]
    pub mcp: bool,
    /// MCP host [default: 127.0.0.1]
    ///
    /// The address the MCP Controller listens on, with --mcp. An address that is not
    /// loopback needs --mcp-token.
    ///
    /// Example: --mcp-host 10.0.0.5. Set in code with GooseDefault::McpHost.
    #[arg(help_heading = "Controllers", long, value_name = "HOST")]
    pub mcp_host: Option<String>,
    /// MCP port [default: 5119]
    ///
    /// The TCP port the MCP Controller listens on, with --mcp.
    ///
    /// Example: --mcp-port 6119. Set in code with GooseDefault::McpPort.
    #[arg(help_heading = "Controllers", long, value_name = "PORT")]
    pub mcp_port: Option<u16>,
    /// MCP auth token
    ///
    /// The token every MCP request must send, as an Authorization: Bearer header. Needed
    /// when --mcp-host is not a loopback address. Better read from the GOOSE_MCP_TOKEN
    /// environment variable: Goose never shows it, but on a command line it shows in ps
    /// and shell history.
    ///
    /// Set in code with GooseDefault::McpToken.
    #[arg(help_heading = "Controllers", long, value_name = "TOKEN")]
    #[serde(serialize_with = "serialize_token")]
    pub mcp_token: Option<String>,
    /// Only the MCP tools that read
    ///
    /// The MCP Controller lists and answers only get_config and get_metrics, so an agent
    /// can watch the load test but not start, stop or change it.
    ///
    /// Set in code with GooseDefault::McpReadOnly.
    #[arg(help_heading = "Controllers", long)]
    pub mcp_read_only: bool,
    /// Offer the MCP set_host tool
    ///
    /// The MCP Controller lists and answers set_host, which points the load test at another
    /// host. Off by default: text from the target reaches the agent through get_metrics, and
    /// could lead it to aim the load at a host that text names. Ignored with
    /// --mcp-read-only.
    ///
    /// Set in code with GooseDefault::McpSetHost.
    #[arg(help_heading = "Controllers", long)]
    pub mcp_set_host: bool,

    /// Request timeout in seconds [default: 60]
    ///
    /// How long each request may take before it fails. A decimal is allowed: 0.5 is half
    /// a second. Rounded to the millisecond, so at least 0.0005.
    ///
    /// Example: --timeout 15. Set in code with GooseDefault::Timeout.
    #[arg(help_heading = "HTTP client", long, value_name = "SECS")]
    pub timeout: Option<String>,
    /// Don't send Accept-Encoding: gzip
    ///
    /// By default, requests ask for gzip compressed responses, which Goose decompresses
    /// only when the load test reads them.
    ///
    /// Set in code with GooseDefault::NoGzip.
    #[arg(help_heading = "HTTP client", long)]
    pub no_gzip: bool,
    /// Keep following the host's redirect
    ///
    /// When a request is redirected to another host, the user sends its later requests to
    /// that host too.
    ///
    /// Set in code with GooseDefault::StickyFollow.
    #[arg(help_heading = "HTTP client", long)]
    pub sticky_follow: bool,
    /// Don't read bodies the test left unread
    ///
    /// By default, Goose reads to the end any response body a transaction drops unread,
    /// before the user's next request and before the transaction ends, so the connection
    /// is reused. With this flag such bodies are dropped, closing their HTTP/1.1
    /// connections, as Goose 0.19 and earlier did. To compare against those runs, add
    /// --http1-only too.
    ///
    /// Set in code with GooseDefault::DropUnreadBodies.
    #[arg(help_heading = "HTTP client", long)]
    pub drop_unread_bodies: bool,
    /// Accept invalid TLS certificates
    ///
    /// Skips TLS certificate validation, for test servers with self signed or expired
    /// certificates.
    ///
    /// Set in code with GooseDefault::AcceptInvalidCerts.
    #[arg(help_heading = "HTTP client", long)]
    pub accept_invalid_certs: bool,
    /// Use HTTP/1.1 only, never HTTP/2
    ///
    /// By default, Goose offers HTTP/2 and HTTP/1.1 over HTTPS and the server
    /// chooses. With this flag Goose offers only HTTP/1.1, as Goose 0.19 and earlier
    /// did by default. Plain HTTP is always HTTP/1.1.
    ///
    /// Set in code with GooseDefault::Http1Only.
    #[arg(help_heading = "HTTP client", long)]
    pub http1_only: bool,
    /// Check Gaggle metrics merging against this run
    ///
    /// Runs the load test as its own Gaggle worker and manager: each second's metrics
    /// delta is encoded, decoded and merged, and at the end the merge must equal the
    /// run's own metrics, graphs and dashboard snapshot. Prints one line on a match;
    /// otherwise writes every difference to gaggle-shadow-diff.txt and fails the run.
    #[cfg(feature = "gaggle")]
    #[arg(help_heading = "Gaggle", long, hide = true)]
    pub gaggle_shadow_merge: bool,
    /// Run as a Gaggle manager
    ///
    /// Waits for --expect-workers workers to connect, splits the load test's users
    /// between them, starts them together, and merges their metrics into its own
    /// reports, dashboard and threshold checks. The manager runs no users itself, and
    /// its Controllers and dashboard control change the whole load test while it runs. A
    /// --throttle-requests below the number of workers is refused. Can't be used with
    /// --worker or --gaggle-shadow-merge.
    #[cfg(feature = "gaggle")]
    #[arg(help_heading = "Gaggle", long)]
    pub manager: bool,
    /// Workers to wait for
    ///
    /// How many workers a --manager waits for before the load test starts; at least 1
    /// and at most 2048. Required with --manager.
    ///
    /// Example: --expect-workers 3.
    #[cfg(feature = "gaggle")]
    #[arg(help_heading = "Gaggle", long, value_name = "N")]
    pub expect_workers: Option<usize>,
    /// Manager bind host [default: 127.0.0.1]
    ///
    /// The address a --manager listens on for workers. An address that is not a loopback
    /// address needs --gaggle-token.
    ///
    /// Example: --manager-bind-host 0.0.0.0.
    #[cfg(feature = "gaggle")]
    #[arg(help_heading = "Gaggle", long, value_name = "HOST")]
    pub manager_bind_host: Option<String>,
    /// Manager bind port [default: 5115]
    ///
    /// The TCP port a --manager listens on for workers.
    ///
    /// Example: --manager-bind-port 6115.
    #[cfg(feature = "gaggle")]
    #[arg(help_heading = "Gaggle", long, value_name = "PORT")]
    pub manager_bind_port: Option<u16>,
    /// Run as a Gaggle worker
    ///
    /// Connects to the manager at --manager-host and runs the share of the load test it
    /// hands out, which every option that shapes the load, the metrics, the reports and the
    /// logs comes with. A worker keeps only --output-dir, --goose-log, --verbose, --quiet,
    /// --log-level, --no-print-metrics, --no-error-summary, the help and list options, and
    /// its own Gaggle options, and refuses every other; it runs no Controller and no
    /// dashboard. Can't be used with --manager.
    #[cfg(feature = "gaggle")]
    #[arg(help_heading = "Gaggle", long)]
    pub worker: bool,
    /// Manager host
    ///
    /// The DNS name or address of the manager a --worker connects to. Required with
    /// --worker.
    ///
    /// Example: --manager-host manager.example.com.
    #[cfg(feature = "gaggle")]
    #[arg(help_heading = "Gaggle", long, value_name = "HOST")]
    pub manager_host: Option<String>,
    /// Manager port [default: 5115]
    ///
    /// The TCP port of the manager a --worker connects to.
    ///
    /// Example: --manager-port 6115.
    #[cfg(feature = "gaggle")]
    #[arg(help_heading = "Gaggle", long, value_name = "PORT")]
    pub manager_port: Option<u16>,
    /// Connect timeout [default: 60s]
    ///
    /// How long a --worker keeps trying to reach its manager, and how long a --manager
    /// waits for all its workers, before giving up with an error.
    ///
    /// Example: --gaggle-connect-timeout 2m.
    #[cfg(feature = "gaggle")]
    #[arg(help_heading = "Gaggle", long, value_name = "TIME")]
    pub gaggle_connect_timeout: Option<String>,
    /// Shared Gaggle token
    ///
    /// A secret the manager and every worker must share; a worker with another token is
    /// turned away. Printable ASCII without spaces. Better read from the GOOSE_GAGGLE_TOKEN
    /// environment variable: Goose never shows it, but on a command line it shows in ps
    /// and shell history. The token, and all Gaggle traffic, cross the network
    /// unencrypted until TLS arrives: run a Gaggle on a network you trust.
    #[cfg(feature = "gaggle")]
    #[arg(help_heading = "Gaggle", long, value_name = "TOKEN")]
    #[serde(serialize_with = "serialize_token")]
    pub gaggle_token: Option<String>,
    /// Don't check the load test matches
    ///
    /// By default the manager turns away a worker whose load test, its scenarios and
    /// transactions, differs from its own.
    #[cfg(feature = "gaggle")]
    #[arg(help_heading = "Gaggle", long)]
    pub no_hash_check: bool,
    /// Heartbeat timeout [default: 10s]
    ///
    /// How long the manager and a worker wait to hear from each other, at least 3s, as
    /// heartbeats go every 2 seconds. A manager marks a silent worker lost and carries
    /// on; a worker that loses its manager stops all its users at once and exits with an
    /// error.
    ///
    /// Example: --gaggle-heartbeat-timeout 30s.
    #[cfg(feature = "gaggle")]
    #[arg(help_heading = "Gaggle", long, value_name = "TIME")]
    pub gaggle_heartbeat_timeout: Option<String>,
    /// Move a lost worker's users
    ///
    /// When a worker is lost during a run, the manager hands its users to the workers
    /// left, each user keeping its scenario, so the run goes on with as many users as
    /// before. Without it the run goes on with the users the other workers run. The
    /// throttle follows the workers left either way.
    #[cfg(feature = "gaggle")]
    #[arg(help_heading = "Gaggle", long)]
    pub gaggle_rebalance: bool,
    /// A Gaggle worker keeps per second graph data when its manager's reports or
    /// dashboard need it, though the worker writes no report itself.
    #[cfg(feature = "gaggle")]
    #[arg(skip)]
    #[serde(skip)]
    pub(crate) gaggle_records_graph: bool,
    /// Which logs a Gaggle worker gzips, by index into the log names: each
    /// one whose name its manager keeps ends in `.gz`, and no other, as one
    /// process writes a log of that name, whatever `--compress` says.
    #[cfg(feature = "gaggle")]
    #[arg(skip)]
    #[serde(skip)]
    pub(crate) gaggle_log_gzip: Option<[bool; crate::runs::LOG_NAMES.len()]>,
}

/// How output shows an auth token (the dashboard's, the MCP Controller's or the
/// Gaggle's): a set token reads [`TOKEN_SHOWN`], and an empty one, which sets no token,
/// reads as it is.
const TOKEN_SHOWN: &str = "(set)";

/// An auth token as output shows it: never the token itself.
fn shown_token(token: &Option<String>) -> Option<&str> {
    token
        .as_deref()
        .map(|token| if token.is_empty() { token } else { TOKEN_SHOWN })
}

/// Serializes an auth token as [`shown_token`] shows it, so no JSON Goose writes, such
/// as a Controller's `config-json`, holds the token.
fn serialize_token<S: serde::Serializer>(
    token: &Option<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    shown_token(token).serialize(serializer)
}

/// The derived `Debug`, except that a set auth token reads `(set)`, never
/// the token: a Controller's `config` is this `Debug`, and a
/// [`GooseUser`](crate::goose::GooseUser)'s configuration is public. Listing every
/// field by name makes a new field a compile error here until it is added.
impl std::fmt::Debug for GooseConfiguration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let GooseConfiguration {
            host,
            users,
            increase_rate,
            increase_time,
            run_time,
            decrease_rate,
            decrease_time,
            iterations,
            test_plan,
            scenarios,
            throttle_requests,
            version,
            list,
            scenarios_list,
            verbose,
            quiet,
            goose_log,
            log_level,
            running_metrics,
            no_print_metrics,
            no_error_summary,
            report_file,
            output_dir,
            keep_runs,
            compress,
            notes,
            report_graph_data,
            render_report,
            baseline_file,
            no_granular_report,
            pdf_print_html,
            #[cfg(feature = "pdf-reports")]
            pdf_scale,
            #[cfg(feature = "pdf-reports")]
            pdf_timeout,
            no_reset_metrics,
            no_metrics,
            no_transaction_metrics,
            no_scenario_metrics,
            no_status_codes,
            co_mitigation,
            threshold,
            no_threshold_abort,
            threshold_abort_delay,
            thresholds,
            request_log,
            request_format,
            request_body,
            transaction_log,
            transaction_format,
            scenario_log,
            scenario_format,
            error_log,
            error_format,
            debug_log,
            debug_format,
            no_debug_body,
            dashboard,
            dashboard_host,
            dashboard_port,
            dashboard_auth_token,
            dashboard_control,
            dashboard_no_auth,
            dashboard_max_clients,
            no_percentiles_over_time,
            no_autostart,
            no_telnet,
            telnet_host,
            telnet_port,
            websocket,
            no_websocket,
            websocket_host,
            websocket_port,
            mcp,
            mcp_host,
            mcp_port,
            mcp_token,
            mcp_read_only,
            mcp_set_host,
            timeout,
            no_gzip,
            sticky_follow,
            drop_unread_bodies,
            accept_invalid_certs,
            http1_only,
            #[cfg(feature = "gaggle")]
            gaggle_shadow_merge,
            #[cfg(feature = "gaggle")]
            manager,
            #[cfg(feature = "gaggle")]
            expect_workers,
            #[cfg(feature = "gaggle")]
            manager_bind_host,
            #[cfg(feature = "gaggle")]
            manager_bind_port,
            #[cfg(feature = "gaggle")]
            worker,
            #[cfg(feature = "gaggle")]
            manager_host,
            #[cfg(feature = "gaggle")]
            manager_port,
            #[cfg(feature = "gaggle")]
            gaggle_connect_timeout,
            #[cfg(feature = "gaggle")]
            gaggle_token,
            #[cfg(feature = "gaggle")]
            no_hash_check,
            #[cfg(feature = "gaggle")]
            gaggle_heartbeat_timeout,
            #[cfg(feature = "gaggle")]
            gaggle_rebalance,
            #[cfg(feature = "gaggle")]
            gaggle_records_graph,
            #[cfg(feature = "gaggle")]
            gaggle_log_gzip,
        } = self;
        let mut debug = f.debug_struct("GooseConfiguration");
        debug
            .field("host", host)
            .field("users", users)
            .field("increase_rate", increase_rate)
            .field("increase_time", increase_time)
            .field("run_time", run_time)
            .field("decrease_rate", decrease_rate)
            .field("decrease_time", decrease_time)
            .field("iterations", iterations)
            .field("test_plan", test_plan)
            .field("scenarios", scenarios)
            .field("throttle_requests", throttle_requests)
            .field("version", version)
            .field("list", list)
            .field("scenarios_list", scenarios_list)
            .field("verbose", verbose)
            .field("quiet", quiet)
            .field("goose_log", goose_log)
            .field("log_level", log_level)
            .field("running_metrics", running_metrics)
            .field("no_print_metrics", no_print_metrics)
            .field("no_error_summary", no_error_summary)
            .field("report_file", report_file)
            .field("output_dir", output_dir)
            .field("keep_runs", keep_runs)
            .field("compress", compress)
            .field("notes", notes)
            .field("report_graph_data", report_graph_data)
            .field("render_report", render_report)
            .field("baseline_file", baseline_file)
            .field("no_granular_report", no_granular_report)
            .field("pdf_print_html", pdf_print_html);
        #[cfg(feature = "pdf-reports")]
        debug
            .field("pdf_scale", pdf_scale)
            .field("pdf_timeout", pdf_timeout);
        debug
            .field("no_reset_metrics", no_reset_metrics)
            .field("no_metrics", no_metrics)
            .field("no_transaction_metrics", no_transaction_metrics)
            .field("no_scenario_metrics", no_scenario_metrics)
            .field("no_status_codes", no_status_codes)
            .field("co_mitigation", co_mitigation)
            .field("threshold", threshold)
            .field("no_threshold_abort", no_threshold_abort)
            .field("threshold_abort_delay", threshold_abort_delay)
            .field("thresholds", thresholds)
            .field("request_log", request_log)
            .field("request_format", request_format)
            .field("request_body", request_body)
            .field("transaction_log", transaction_log)
            .field("transaction_format", transaction_format)
            .field("scenario_log", scenario_log)
            .field("scenario_format", scenario_format)
            .field("error_log", error_log)
            .field("error_format", error_format)
            .field("debug_log", debug_log)
            .field("debug_format", debug_format)
            .field("no_debug_body", no_debug_body)
            .field("dashboard", dashboard)
            .field("dashboard_host", dashboard_host)
            .field("dashboard_port", dashboard_port)
            .field("dashboard_auth_token", &shown_token(dashboard_auth_token))
            .field("dashboard_control", dashboard_control)
            .field("dashboard_no_auth", dashboard_no_auth)
            .field("dashboard_max_clients", dashboard_max_clients)
            .field("no_percentiles_over_time", no_percentiles_over_time)
            .field("no_autostart", no_autostart)
            .field("no_telnet", no_telnet)
            .field("telnet_host", telnet_host)
            .field("telnet_port", telnet_port)
            .field("websocket", websocket)
            .field("no_websocket", no_websocket)
            .field("websocket_host", websocket_host)
            .field("websocket_port", websocket_port)
            .field("mcp", mcp)
            .field("mcp_host", mcp_host)
            .field("mcp_port", mcp_port)
            .field("mcp_token", &shown_token(mcp_token))
            .field("mcp_read_only", mcp_read_only)
            .field("mcp_set_host", mcp_set_host)
            .field("timeout", timeout)
            .field("no_gzip", no_gzip)
            .field("sticky_follow", sticky_follow)
            .field("drop_unread_bodies", drop_unread_bodies)
            .field("accept_invalid_certs", accept_invalid_certs)
            .field("http1_only", http1_only);
        #[cfg(feature = "gaggle")]
        debug
            .field("gaggle_shadow_merge", gaggle_shadow_merge)
            .field("manager", manager)
            .field("expect_workers", expect_workers)
            .field("manager_bind_host", manager_bind_host)
            .field("manager_bind_port", manager_bind_port)
            .field("worker", worker)
            .field("manager_host", manager_host)
            .field("manager_port", manager_port)
            .field("gaggle_connect_timeout", gaggle_connect_timeout)
            .field("gaggle_token", &shown_token(gaggle_token))
            .field("no_hash_check", no_hash_check)
            .field("gaggle_heartbeat_timeout", gaggle_heartbeat_timeout)
            .field("gaggle_rebalance", gaggle_rebalance)
            .field("gaggle_records_graph", gaggle_records_graph)
            .field("gaggle_log_gzip", gaggle_log_gzip);
        debug.finish()
    }
}

/// The book page that documents every runtime option.
const RUNTIME_OPTIONS_URL: &str = "https://www.goose.rs/getting-started/runtime-options.html";

/// The help width when neither a terminal nor `COLUMNS` gives one.
const DEFAULT_HELP_WIDTH: usize = 80;

/// The widest Goose wraps help, so the long paragraphs stay readable on a wide terminal.
const MAX_HELP_WIDTH: usize = 120;

/// The width to wrap help to: the terminal's when stdout is one, otherwise `COLUMNS`
/// when it is set, otherwise 80, and never more than 120.
fn help_width() -> usize {
    help_width_from(
        terminal_size::terminal_size_of(std::io::stdout())
            .map(|(terminal_size::Width(width), _)| usize::from(width)),
        std::env::var("COLUMNS").ok(),
    )
}

/// The help width from the terminal's width and the value of `COLUMNS`, if any.
fn help_width_from(terminal: Option<usize>, columns: Option<String>) -> usize {
    terminal
        .filter(|width| *width > 0)
        .or_else(|| {
            columns
                .and_then(|columns| columns.trim().parse().ok())
                .filter(|width| *width > 0)
        })
        .unwrap_or(DEFAULT_HELP_WIDTH)
        .min(MAX_HELP_WIDTH)
}

/// The name of the running load test, as help and errors show it.
fn program_name() -> String {
    std::env::args_os()
        .next()
        .as_deref()
        .map(std::path::Path::new)
        .and_then(std::path::Path::file_stem)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "loadtest".to_string())
}

/// The first line of `-h` and `--help`, naming the Goose version that prints it.
const HELP_ABOUT: &str = concat!(
    "Goose ",
    env!("CARGO_PKG_VERSION"),
    ": an HTTP(S) load testing tool written in Rust"
);

/// The command line Goose parses, its help wrapped to `width` columns and its usage and
/// examples naming the load test `name`.
fn command(name: &str, width: usize) -> clap::Command {
    let examples = format!(
        "Examples:\n  \
         {name} -H http://localhost:8080 -u 10 -r 2 -t 5m\n  \
         {name} -H http://localhost:8080 -u 10 -r 2 -t 5m --report-file report.html"
    );
    let command = GooseConfiguration::augment_args(
        clap::Command::new(env!("CARGO_PKG_NAME"))
            .bin_name(name)
            .before_help(
                "Use -h for a summary of each option, --help for details, defaults and examples.",
            )
            .after_help(format!(
                "{examples}\n\n\
                 Run with --help for details, defaults and examples.\n\
                 {RUNTIME_OPTIONS_URL}"
            ))
            .after_long_help(format!(
                "{examples}\n\n\
                 Most options can also be set in code with GooseDefault; the command line \
                 wins. A value that begins with a hyphen goes after =, as in \
                 --goose-log=-run.log.\n\
                 {RUNTIME_OPTIONS_URL}"
            ))
            .help_template(
                "{about}\n\n{usage-heading} {usage}\n\n{before-help}{all-args}{after-help}",
            )
            .term_width(width)
            .disable_help_flag(true)
            .disable_version_flag(true)
            // A repeated option keeps its last value.
            .args_override_self(true)
            // A negative number is a value, which the option then refuses with its own
            // reason; any other argument that begins with a hyphen is an option.
            .allow_negative_numbers(true),
    );
    // Set after the derive, which would otherwise take the structure's documentation.
    let command = command.about(HELP_ABOUT).long_about(None);
    // -h and --help lead the Information heading, ahead of -V.
    let order = command
        .get_arguments()
        .find(|arg| arg.get_id() == "version")
        .map(clap::Arg::get_display_order)
        .unwrap_or_default();
    command.arg(
        clap::Arg::new("help")
            .short('h')
            .long("help")
            .action(clap::ArgAction::Help)
            .help("Print help (--help for more)")
            .long_help(
                "Print help: -h prints a summary of each option, --help this full reference.",
            )
            .help_heading("Information")
            .display_order(order),
    )
}

/// The values `--co-mitigation` takes, and the abbreviations of each.
fn co_mitigation_parser() -> impl TypedValueParser<Value = GooseCoordinatedOmissionMitigation> {
    PossibleValuesParser::new([
        PossibleValue::new("average").aliases(["ave", "aver", "avg", "mean"]),
        PossibleValue::new("maximum").aliases(["ma", "max", "maxi"]),
        PossibleValue::new("minimum").aliases(["mi", "min", "mini"]),
        PossibleValue::new("disabled").aliases(["di", "dis", "disable", "none", "no"]),
    ])
    .map(|value| {
        value
            .parse()
            .expect("every possible value names a mitigation")
    })
}

/// The values the log format options take.
fn log_format_parser() -> impl TypedValueParser<Value = GooseLogFormat> {
    PossibleValuesParser::new([
        PossibleValue::new("json").alias("jsn"),
        PossibleValue::new("csv"),
        PossibleValue::new("raw"),
        PossibleValue::new("pretty"),
    ])
    .map(|value| value.parse().expect("every possible value names a format"))
}

/// clap's own parsing builds the same command line as Goose's entry points: the help
/// template, the `-h` and `--help` split and the help width.
impl clap::CommandFactory for GooseConfiguration {
    fn command() -> clap::Command {
        command(&program_name(), help_width())
    }

    fn command_for_update() -> clap::Command {
        <Self as clap::CommandFactory>::command()
    }
}

/// With every option that takes a value an `Option`, a `Vec` or a count, clap's
/// `parse()`, `try_parse()` and `try_parse_from()` leave an absent option at `None`.
impl clap::Parser for GooseConfiguration {}

impl GooseConfiguration {
    /// Parses the command line of the running program into a configuration.
    ///
    /// Prints help to stdout and exits with status 0 when `-h` or `--help` is passed.
    /// Prints an error and exits with status 2 when the command line is invalid.
    ///
    /// # Example
    /// ```rust,no_run
    /// use goose::config::GooseConfiguration;
    ///
    /// let configuration = GooseConfiguration::parse_args_default_or_exit();
    /// ```
    pub fn parse_args_default_or_exit() -> Self {
        <Self as clap::Parser>::try_parse().unwrap_or_else(|e| {
            if e.kind() == ErrorKind::DisplayHelp {
                // A closed pipe, as `| head` leaves, is not an error.
                let mut stdout = std::io::stdout().lock();
                let _ = stdout.write_all(tidy_help(&e.to_string()).as_bytes());
                let _ = stdout.flush();
                std::process::exit(0);
            }
            let args: Vec<String> = std::env::args_os()
                .skip(1)
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            match hyphen_value_tip(&args) {
                Some(tip) => {
                    let _ = e.print();
                    eprintln!("\n{tip}");
                    std::process::exit(e.exit_code())
                }
                None => e.exit(),
            }
        })
    }

    /// Parses `args` into a configuration. The program name is omitted from `args`.
    ///
    /// An invalid command line, or `-h` or `--help`, is a [`GooseError::InvalidOption`]
    /// naming the option, its value and why it was refused.
    ///
    /// # Example
    /// ```rust
    /// use goose::config::GooseConfiguration;
    ///
    /// let configuration =
    ///     GooseConfiguration::parse_args_default(&["--users", "4", "-t", "30s"]).unwrap();
    /// assert_eq!(configuration.users, Some(4));
    /// assert_eq!(configuration.run_time.as_deref(), Some("30s"));
    /// ```
    pub fn parse_args_default<S: AsRef<str>>(args: &[S]) -> Result<Self, GooseError> {
        let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
        let program = program_name();
        <Self as clap::Parser>::try_parse_from(
            std::iter::once(program.as_str()).chain(args.iter().copied()),
        )
        .map_err(|e| invalid_option(&e, &args))
    }
}

/// Help as Goose prints it: clap's, without the spaces clap leaves at the end of the
/// blank lines between paragraphs, and with one closing newline.
fn tidy_help(help: &str) -> String {
    let mut tidy = help
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim_end()
        .to_string();
    tidy.push('\n');
    tidy
}

/// A tip for a command line that gives an option a value beginning with a hyphen as
/// its own argument, as `--goose-log -run.log`: clap reads that value as another
/// option, so the option has no value, or the value is an unknown option. A
/// negative number, as `--users -1`, gets a tip that the option takes none. The tip
/// names the option, never the value, which can be a `--dashboard-auth-token`.
fn hyphen_value_tip(args: &[&str]) -> Option<String> {
    let command = command("loadtest", DEFAULT_HELP_WIDTH);
    args.windows(2).find_map(|pair| {
        let (option, value) = (pair[0], pair[1]);
        // A lone hyphen is a value, as clap reads it.
        if !value.starts_with('-') || value == "-" {
            return None;
        }
        let takes_value = command.get_arguments().any(|arg| {
            let named = match option.strip_prefix("--") {
                Some(long) => arg.get_long() == Some(long),
                None => {
                    let mut short = option.strip_prefix('-').unwrap_or_default().chars();
                    short.next().is_some_and(|c| arg.get_short() == Some(c))
                        && short.next().is_none()
                }
            };
            named && arg.get_action().takes_values()
        });
        takes_value.then(|| {
            // A negative number is refused whichever way it is given: clap
            // takes one as the value of an option that takes text.
            let negative = value[1..].starts_with(|c: char| c.is_ascii_digit() || c == '.')
                && value.parse::<f64>().is_ok();
            if negative {
                format!("tip: {option} takes no negative number")
            } else {
                format!(
                    "tip: a value that begins with a hyphen goes after =, as in {option}=<value>"
                )
            }
        })
    })
}

/// A clap error as a [`GooseError::InvalidOption`]: the option and value clap names,
/// and clap's message without its prefix, usage or tips. The rest of the command line
/// is never copied in: it can hold a `--dashboard-auth-token`, and load tests print
/// this error.
fn invalid_option(error: &clap::Error, args: &[&str]) -> GooseError {
    let context = |kind| match error.get(kind) {
        Some(ContextValue::String(value)) => Some(value.clone()),
        _ => None,
    };
    if error.kind() == ErrorKind::DisplayHelp {
        // clap names no argument for help; name the flag as it was given.
        let flag = args
            .iter()
            .find(|arg| matches!(**arg, "-h" | "--help"))
            .unwrap_or(&"--help");
        return GooseError::InvalidOption {
            option: flag.to_string(),
            value: String::new(),
            detail: "help was requested".to_string(),
        };
    }
    let message = error.to_string();
    let line = message.lines().next().unwrap_or_default();
    let line = line.strip_prefix("error: ").unwrap_or(line);
    // clap lists the valid values on a line of their own.
    let detail = match error.get(ContextKind::ValidValue) {
        Some(ContextValue::Strings(values)) if !values.is_empty() => {
            format!("{line}; possible values: {}", values.join(", "))
        }
        _ => line.to_string(),
    };
    let detail = match hyphen_value_tip(args) {
        Some(tip) => format!("{detail}; {tip}"),
        None => detail,
    };
    // An unexpected argument is both the option and the value clap refused.
    let option = context(ContextKind::InvalidArg).unwrap_or_default();
    let value = context(ContextKind::InvalidValue).unwrap_or_else(|| option.clone());
    GooseError::InvalidOption {
        option,
        value,
        detail,
    }
}

/// Optionally defines a subset of active Scenarios to run during a load test.
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct Scenarios {
    pub active: Vec<String>,
}
/// Implement [`FromStr`] to convert `"foo,bar"` comma separated string to a vector of strings.
impl FromStr for Scenarios {
    type Err = GooseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        // Convert string into a vector of string.
        let mut active: Vec<String> = Vec::new();
        // Multiple Scenarios can be defined as a comma separated list.
        let lines = s.split(',');
        for line in lines {
            // Ignore white space an case.
            let scenario = line.trim().to_lowercase();
            // Valid scenario names are alphanumeric, with optional * wildcards,
            // and the _ that tells apart scenarios registered with one name.
            if scenario
                .chars()
                .all(|c| c.is_alphanumeric() || c == '*' || c == '_')
            {
                active.push(scenario);
            } else {
                // The caller reports the error: clap for the command line, the
                // caller of `set_default` in code.
                return Err(GooseError::InvalidOption {
                    option: "`configuration.scenarios`".to_string(),
                    value: line.to_string(),
                    detail: format!(
                        "'{}' is not a scenario name: use letters, digits and _, with * as \
                         a wildcard; --scenarios-list prints the names.",
                        line.trim()
                    ),
                });
            }
        }
        // The listed scenarios are only valid if the logic gets this far.
        Ok(Scenarios { active })
    }
}

/// Parses `--scenarios` for clap, whose error message is the `Display` of the error:
/// for a [`GooseError`] that is a generic sentence, so this returns the detail.
fn scenarios_parser(value: &str) -> Result<Scenarios, String> {
    value.parse().map_err(|e| match e {
        GooseError::InvalidOption { detail, .. } => detail,
        other => other.to_string(),
    })
}

/// Optional default values for Goose run-time options.
///
/// These custom defaults can be configured using [`GooseDefaultType::set_default()`].
#[derive(Clone, Default)]
pub(crate) struct GooseDefaults {
    /// An optional default host to run this load test against.
    pub host: Option<String>,
    /// An optional default number of users to simulate.
    pub users: Option<usize>,
    /// An optional default number of clients to start per second.
    pub increase_rate: Option<String>,
    /// An optional default number of seconds for the test to increase users.
    pub increase_time: Option<usize>,
    /// An optional default number of clients to stop per second.
    pub decrease_rate: Option<String>,
    /// An optional default number of seconds for the test to decrease users.
    pub decrease_time: Option<usize>,
    /// An optional default number of seconds for the test to run.
    pub run_time: Option<usize>,
    /// An optional default test plan.
    pub test_plan: Option<TestPlan>,
    /// An optional default test plan.
    pub iterations: Option<usize>,
    /// Optional default scenarios.
    pub scenarios: Option<Scenarios>,
    /// An optional default log level.
    pub log_level: Option<u8>,
    /// An optional default for the goose log file name.
    pub goose_log: Option<String>,
    /// An optional default value for quiet level.
    pub quiet: Option<u8>,
    /// An optional default value for verbosity level.
    pub verbose: Option<u8>,
    /// An optional default for printing running metrics.
    pub running_metrics: Option<usize>,
    /// An optional default for not resetting metrics after all users started.
    pub no_reset_metrics: Option<bool>,
    /// An optional default for not tracking metrics.
    pub no_metrics: Option<bool>,
    /// An optional default for not tracking transaction metrics.
    pub no_transaction_metrics: Option<bool>,
    /// An optional default for not tracking scenario metrics.
    pub no_scenario_metrics: Option<bool>,
    /// An optional default for not displaying metrics at the end of the load test.
    pub no_print_metrics: Option<bool>,
    /// An optional default for not displaying an error summary.
    pub no_error_summary: Option<bool>,
    /// An optional default for the html-formatted report file name.
    pub report_file: Option<Vec<String>>,
    /// An optional default for the baseline JSON report file name.
    #[allow(dead_code)]
    pub baseline_file: Option<String>,
    /// An optional default for the flag that disables granular data in HTML report graphs.
    pub no_granular_report: Option<bool>,
    /// An optional default for the run's folder.
    pub output_dir: Option<String>,
    /// An optional default for how many saved runs to keep.
    pub keep_runs: Option<usize>,
    /// An optional default for the notes stored with the run's reports.
    pub notes: Option<String>,
    /// An optional default for gzipping each file in the run's folder, and the gzip level.
    pub compress: Option<u32>,
    /// An optional default for adding graph data to the JSON report.
    pub report_graph_data: Option<bool>,
    /// An optional default for the requests log file name.
    pub request_log: Option<String>,
    /// An optional default for the requests log file format.
    pub request_format: Option<GooseLogFormat>,
    /// An optional default for logging the request body.
    pub request_body: Option<bool>,
    /// An optional default for the transaction log file name.
    pub transaction_log: Option<String>,
    /// An optional default for the transaction log file format.
    pub transaction_format: Option<GooseLogFormat>,
    /// An optional default for the scenario log file name.
    pub scenario_log: Option<String>,
    /// An optional default for the scenario log file format.
    pub scenario_format: Option<GooseLogFormat>,
    /// An optional default for the error log file name.
    pub error_log: Option<String>,
    /// An optional default for the error log format.
    pub error_format: Option<GooseLogFormat>,
    /// An optional default for the debug log file name.
    pub debug_log: Option<String>,
    /// An optional default for the debug log format.
    pub debug_format: Option<GooseLogFormat>,
    /// An optional default for not logging response body in debug log.
    pub no_debug_body: Option<bool>,
    /// An optional default for not enabling telnet Controller thread.
    pub no_telnet: Option<bool>,
    /// An optional default for enabling the WebSocket Controller.
    pub websocket: Option<bool>,
    /// An optional default for not enabling WebSocket Controller thread, which is now
    /// off unless enabled.
    pub no_websocket: Option<bool>,
    /// An optional default for not auto-starting the load test.
    pub no_autostart: Option<bool>,
    /// An optional default for not setting the gzip Accept-Encoding header.
    pub no_gzip: Option<bool>,
    /// An optional default number of seconds to timeout requests.
    pub timeout: Option<String>,
    /// An optional default for coordinated omission mitigation.
    pub co_mitigation: Option<GooseCoordinatedOmissionMitigation>,
    /// The default thresholds, one for each `set_default(GooseDefault::Threshold, ..)`.
    pub threshold: Vec<String>,
    /// An optional default for judging thresholds only at the end of the run.
    pub no_threshold_abort: Option<bool>,
    /// An optional default number of seconds to wait before a threshold can stop the run.
    pub threshold_abort_delay: Option<usize>,
    /// An optional default to not track status code metrics.
    pub no_status_codes: Option<bool>,
    /// An optional default maximum requests per second.
    pub throttle_requests: Option<usize>,
    /// An optional default to follows base_url redirect with subsequent request.
    pub sticky_follow: Option<bool>,
    /// An optional default to drop response bodies the test left unread.
    pub drop_unread_bodies: Option<bool>,
    /// An optional default for host telnet Controller listens on.
    pub telnet_host: Option<String>,
    /// An optional default for port telnet Controller listens on.
    pub telnet_port: Option<u16>,
    /// An optional default for host WebSocket Controller listens on.
    pub websocket_host: Option<String>,
    /// An optional default for port WebSocket Controller listens on.
    pub websocket_port: Option<u16>,
    /// An optional default for enabling the MCP Controller.
    pub mcp: Option<bool>,
    /// An optional default for host MCP Controller listens on.
    pub mcp_host: Option<String>,
    /// An optional default for port MCP Controller listens on.
    pub mcp_port: Option<u16>,
    /// An optional default for the MCP Controller's Bearer token.
    pub mcp_token: Option<String>,
    /// An optional default for listing only the MCP tools that read.
    pub mcp_read_only: Option<bool>,
    /// An optional default for listing the MCP set_host tool.
    pub mcp_set_host: Option<bool>,
    /// An optional default for enabling the live web dashboard.
    pub dashboard: Option<bool>,
    /// An optional default for enabling dashboard control endpoints.
    pub dashboard_control: Option<bool>,
    /// An optional default for allowing dashboard access and control without a token.
    pub dashboard_no_auth: Option<bool>,
    /// An optional default for host the dashboard listens on.
    pub dashboard_host: Option<String>,
    /// An optional default for port the dashboard listens on.
    pub dashboard_port: Option<u16>,
    /// An optional default for the dashboard auth token.
    pub dashboard_auth_token: Option<String>,
    /// An optional default for max concurrent dashboard SSE clients.
    pub dashboard_max_clients: Option<u32>,
    /// An optional default for not tracking response times by second.
    pub no_percentiles_over_time: Option<bool>,
    /// An optional default for not validating https certificates.
    pub accept_invalid_certs: Option<bool>,
    /// An optional default for using HTTP/1.1 only.
    pub http1_only: Option<bool>,
    /// An optional default for the PDF scale factor.
    #[cfg(feature = "pdf-reports")]
    pub pdf_scale: Option<f64>,
    /// An optional default for PDF generation timeout (seconds).
    #[cfg(feature = "pdf-reports")]
    pub pdf_timeout: Option<u64>,
}

impl GooseDefaults {
    /// Clear every log default: each log, its format, and whether the
    /// request log holds bodies and the debug log none. A Gaggle worker
    /// writes the logs its manager asks for, and no other.
    #[cfg(feature = "gaggle")]
    pub(crate) fn clear_logs(&mut self) {
        let GooseDefaults {
            request_log,
            request_format,
            request_body,
            transaction_log,
            transaction_format,
            scenario_log,
            scenario_format,
            error_log,
            error_format,
            debug_log,
            debug_format,
            no_debug_body,
            ..
        } = self;
        for log in [
            request_log,
            transaction_log,
            scenario_log,
            error_log,
            debug_log,
        ] {
            *log = None;
        }
        for format in [
            request_format,
            transaction_format,
            scenario_format,
            error_format,
            debug_format,
        ] {
            *format = None;
        }
        *request_body = None;
        *no_debug_body = None;
    }
}

/// Defines all [`GooseConfiguration`] options that can be programmatically configured with
/// a custom default.
///
/// These custom defaults can be configured using [`GooseDefaultType::set_default()`].
#[derive(Debug)]
pub enum GooseDefault {
    /// An optional default host to run this load test against.
    Host,
    /// An optional default number of users to simulate.
    Users,
    /// An optional default number of clients to start per second.
    IncreaseRate,
    /// An optional default number of seconds for the test to increase users.
    IncreaseTime,
    /// An optional default number of clients to stop per second.
    DecreaseRate,
    /// An optional default number of seconds for the test to decrease users.
    DecreaseTime,
    /// An optional default number of seconds for the test to run.
    RunTime,
    /// An optional default test plan.
    TestPlan,
    /// An optional default number of iterations to run scenarios then exit.
    Iterations,
    /// Optional default list of scenarios to run.
    Scenarios,
    /// An optional default log level.
    LogLevel,
    /// An optional default for the log file name.
    GooseLog,
    /// An optional default value for quiet level.
    Quiet,
    /// An optional default value for verbosity level.
    Verbose,
    /// An optional default for printing running metrics.
    RunningMetrics,
    /// An optional default for not resetting metrics after all users started.
    NoResetMetrics,
    /// An optional default for not tracking metrics.
    NoMetrics,
    /// An optional default for not tracking transaction metrics.
    NoTransactionMetrics,
    /// An optional default for not tracking scneario metrics.
    NoScenarioMetrics,
    /// An optional default for not displaying metrics at end of load test.
    NoPrintMetrics,
    /// An optional default for not displaying an error summary.
    NoErrorSummary,
    /// An optional default for the report file name.
    ReportFile,
    /// An optional default for the baseline file name.
    BaselineFile,
    /// An optional default for the flag that disables granular data in HTML report graphs.
    NoGranularData,
    /// An optional default for the run's folder.
    OutputDir,
    /// An optional default for how many saved runs to keep.
    KeepRuns,
    /// An optional default for the notes stored with the run's reports.
    Notes,
    /// An optional default for gzipping each file in the run's folder, and the gzip level, 1 to 9.
    Compress,
    /// An optional default for adding graph data to the JSON report.
    ReportGraphData,
    /// An optional default for the request log file name.
    RequestLog,
    /// An optional default for the request log file format.
    RequestFormat,
    /// An optional default for logging the request body.
    RequestBody,
    /// An optional default for the transaction log file name.
    TransactionLog,
    /// An optional default for the transaction log file format.
    TransactionFormat,
    /// An optional default for the scenario log file name.
    ScenarioLog,
    /// An optional default for the scenario log file format.
    ScenarioFormat,
    /// An optional default for the error log file name.
    ErrorLog,
    /// An optional default for the error log format.
    ErrorFormat,
    /// An optional default for the debug log file name.
    DebugLog,
    /// An optional default for the debug log format.
    DebugFormat,
    /// An optional default for not logging the response body in the debug log.
    NoDebugBody,
    /// An optional default for not enabling telnet Controller thread.
    NoTelnet,
    /// An optional default for enabling the WebSocket Controller, which is off by default.
    WebSocket,
    /// An optional default for not enabling the WebSocket Controller. It is now off by
    /// default, so this only warns; it can't be used with [`GooseDefault::WebSocket`].
    NoWebSocket,
    /// An optional default for coordinated omission mitigation.
    CoordinatedOmissionMitigation,
    /// A pass/fail rule, such as `p95<500ms`. Each call adds one rule; rules given
    /// with `--threshold` replace every rule set here.
    Threshold,
    /// An optional default for judging thresholds only at the end of the run.
    NoThresholdAbort,
    /// An optional default number of seconds to wait before a threshold can stop the run.
    ThresholdAbortDelay,
    /// An optional default for not automatically starting load test.
    NoAutoStart,
    /// An optional default timeout for all requests, in seconds.
    Timeout,
    /// An optional default for not setting the gzip Accept-Encoding header.
    NoGzip,
    /// An optional default to not track status code metrics.
    NoStatusCodes,
    /// An optional default maximum requests per second.
    ThrottleRequests,
    /// An optional default to follows base_url redirect with subsequent request.
    StickyFollow,
    /// An optional default to drop response bodies the test left unread, as Goose 0.19
    /// and earlier did, instead of reading them to the end.
    DropUnreadBodies,
    /// An optional default for host telnet Controller listens on, 127.0.0.1 if unset; any
    /// other address prints a warning at startup, as the Controller has no authentication.
    TelnetHost,
    /// An optional default for port telnet Controller listens on.
    TelnetPort,
    /// An optional default for host WebSocket Controller listens on, 127.0.0.1 if unset;
    /// any other address prints a warning at startup, as the Controller has no
    /// authentication.
    WebSocketHost,
    /// An optional default for port WebSocket Controller listens on.
    WebSocketPort,
    /// An optional default for enabling the MCP Controller, which is off by default and
    /// needs the `mcp` feature.
    Mcp,
    /// An optional default for host MCP Controller listens on, 127.0.0.1 if unset; any
    /// address that is not loopback needs [`GooseDefault::McpToken`].
    McpHost,
    /// An optional default for port MCP Controller listens on.
    McpPort,
    /// An optional default for the Bearer token every MCP request must send.
    McpToken,
    /// An optional default for listing only the MCP tools that read.
    McpReadOnly,
    /// An optional default for listing the MCP `set_host` tool, which is off by default.
    McpSetHost,
    /// An optional default for enabling the live web dashboard. Needs the
    /// `dashboard` feature, one of Goose's default features.
    Dashboard,
    /// An optional default for enabling dashboard control endpoints.
    DashboardControl,
    /// An optional default for allowing dashboard access and control without a token.
    DashboardNoAuth,
    /// An optional default for host the dashboard listens on.
    DashboardHost,
    /// An optional default for port the dashboard listens on.
    DashboardPort,
    /// An optional default for the dashboard auth token.
    DashboardAuthToken,
    /// An optional default for max concurrent dashboard SSE clients.
    DashboardMaxClients,
    /// An optional default for not tracking response times by second in the dashboard.
    NoPercentilesOverTime,
    /// An optional default for not validating https certificates.
    AcceptInvalidCerts,
    /// An optional default for the PDF scale factor.
    #[cfg(feature = "pdf-reports")]
    PdfScale,
    /// An optional default for PDF generation timeout (seconds).
    #[cfg(feature = "pdf-reports")]
    PdfTimeout,
    /// An optional default for using HTTP/1.1 only.
    Http1Only,
}

/// Most run-time options can be programmatically configured with custom defaults.
///
/// For example, you can optionally configure a default host for the load test. This is
/// used if no per-[`Scenario`](../struct.Scenario.html) host is defined, no
/// [`--host`](./enum.GooseDefault.html#variant.Host) CLI option is configured, and if
/// the [`Transaction`](../struct.Transaction.html) itself doesn't hard-code the host in
/// the base url of its request. In that case, this host is added to all requests.
///
/// In the following example, the load test is programmatically configured with
/// [`GooseDefaultType::set_default`] to default to running against a local development
/// container. The [`--host`](./enum.GooseDefault.html#variant.Host) run time option
/// can be used at start time to override the host value, and the
/// [`GooseControllerCommand::host`](../controller/enum.GooseControllerCommand.html#variant.Host)
/// Controller command can be used to change the host value of an
/// [`AttackPhase::idle`](../enum.AttackPhase.html#variant.Idle) load test.
///
/// # Example
/// ```rust
/// use goose::prelude::*;
///
/// #[tokio::main]
/// async fn main() -> Result<(), GooseError> {
///     GooseAttack::initialize()?
///         .set_default(GooseDefault::Host, "local.dev")?;
///
///     Ok(())
/// }
/// ```
///
/// The following run-time options can be configured with a custom default using a
/// borrowed string slice ([`&str`]):
///  - [`GooseDefault::BaselineFile`]
///  - [`GooseDefault::DebugLog`]
///  - [`GooseDefault::ErrorLog`]
///  - [`GooseDefault::GooseLog`]
///  - [`GooseDefault::IncreaseRate`]
///  - [`GooseDefault::DecreaseRate`]
///  - [`GooseDefault::Host`]
///  - [`GooseDefault::ReportFile`]
///  - [`GooseDefault::OutputDir`]
///  - [`GooseDefault::Notes`]
///  - [`GooseDefault::RequestLog`]
///  - [`GooseDefault::ScenarioLog`]
///  - [`GooseDefault::Scenarios`]
///  - [`GooseDefault::TelnetHost`]
///  - [`GooseDefault::TestPlan`]
///  - [`GooseDefault::Threshold`]
///  - [`GooseDefault::Timeout`]
///  - [`GooseDefault::TransactionLog`]
///  - [`GooseDefault::WebSocketHost`]
///  - [`GooseDefault::DashboardHost`]
///  - [`GooseDefault::DashboardAuthToken`]
///  - [`GooseDefault::McpHost`]
///  - [`GooseDefault::McpToken`]
///
/// The following run-time options can be configured with a custom default using a
/// [`usize`] integer:
///  - [`GooseDefault::Users`]
///  - [`GooseDefault::Compress`]
///  - [`GooseDefault::KeepRuns`]
///  - [`GooseDefault::IncreaseTime`]
///  - [`GooseDefault::DecreaseTime`]
///  - [`GooseDefault::RunTime`]
///  - [`GooseDefault::ThresholdAbortDelay`]
///  - [`GooseDefault::Iterations`]
///  - [`GooseDefault::RunningMetrics`]
///  - [`GooseDefault::LogLevel`]
///  - [`GooseDefault::Quiet`]
///  - [`GooseDefault::Verbose`]
///  - [`GooseDefault::ThrottleRequests`]
///  - [`GooseDefault::TelnetPort`]
///  - [`GooseDefault::WebSocketPort`]
///  - [`GooseDefault::McpPort`]
///  - [`GooseDefault::DashboardPort`]
///  - [`GooseDefault::DashboardMaxClients`]
///  - `GooseDefault::PdfTimeout` (with the `pdf-reports` feature)
///
/// The following run-time options can be configured with a custom default using a
/// [`f64`] float:
///  - `GooseDefault::PdfScale` (with the `pdf-reports` feature)
///
/// The following run-time flags can be configured with a custom default using a
/// [`bool`] (and otherwise default to [`false`]).
///  - [`GooseDefault::NoResetMetrics`]
///  - [`GooseDefault::NoPrintMetrics`]
///  - [`GooseDefault::NoMetrics`]
///  - [`GooseDefault::NoThresholdAbort`]
///  - [`GooseDefault::NoTransactionMetrics`]
///  - [`GooseDefault::NoScenarioMetrics`]
///  - [`GooseDefault::RequestBody`]
///  - [`GooseDefault::NoErrorSummary`]
///  - [`GooseDefault::NoDebugBody`]
///  - [`GooseDefault::NoTelnet`]
///  - [`GooseDefault::WebSocket`]
///  - [`GooseDefault::NoWebSocket`]
///  - [`GooseDefault::Mcp`]
///  - [`GooseDefault::McpReadOnly`]
///  - [`GooseDefault::McpSetHost`]
///  - [`GooseDefault::NoAutoStart`]
///  - [`GooseDefault::NoGzip`]
///  - [`GooseDefault::NoStatusCodes`]
///  - [`GooseDefault::StickyFollow`]
///  - [`GooseDefault::DropUnreadBodies`]
///  - [`GooseDefault::NoGranularData`]
///  - [`GooseDefault::ReportGraphData`]
///  - [`GooseDefault::Dashboard`]
///  - [`GooseDefault::DashboardControl`]
///  - [`GooseDefault::DashboardNoAuth`]
///  - [`GooseDefault::NoPercentilesOverTime`]
///  - [`GooseDefault::AcceptInvalidCerts`]
///  - [`GooseDefault::Http1Only`]
///
/// The following run-time flags can be configured with a custom default using a
/// [`GooseLogFormat`].
///  - [`GooseDefault::RequestFormat`]
///  - [`GooseDefault::TransactionFormat`]
///  - [`GooseDefault::ScenarioFormat`]
///  - [`GooseDefault::ErrorFormat`]
///  - [`GooseDefault::DebugFormat`]
///
/// The following run-time flags can be configured with a custom default using a
/// [`GooseCoordinatedOmissionMitigation`].
///  - [`GooseDefault::CoordinatedOmissionMitigation`]
pub trait GooseDefaultType<T> {
    /// Sets a [`GooseDefault`] to the provided value. The required type of each option
    /// is documented in [`GooseDefaultType`].
    ///
    /// # Example
    /// ```rust
    /// use goose::prelude::*;
    ///
    /// #[tokio::main]
    /// async fn main() -> Result<(), GooseError> {
    ///     GooseAttack::initialize()?
    ///         // Do not reset the metrics after the load test finishes starting.
    ///         .set_default(GooseDefault::NoResetMetrics, true)?
    ///         // Do not display info level logs while the test runs.
    ///         .set_default(GooseDefault::Quiet, 1)?
    ///         // Log all requests made during the test to `./goose-request.log`.
    ///         .set_default(GooseDefault::RequestLog, "goose-request.log")?;
    ///
    ///     Ok(())
    /// }
    /// ```
    fn set_default(self, key: GooseDefault, value: T) -> Result<Box<Self>, GooseError>;
}
impl GooseDefaultType<&str> for GooseAttack {
    /// Sets [`GooseDefault`] to a [`&str`] value.
    fn set_default(mut self, key: GooseDefault, value: &str) -> Result<Box<Self>, GooseError> {
        match key {
            // Set valid defaults.
            GooseDefault::DebugLog => self.defaults.debug_log = Some(value.to_string()),
            GooseDefault::ErrorLog => self.defaults.error_log = Some(value.to_string()),
            GooseDefault::GooseLog => self.defaults.goose_log = Some(value.to_string()),
            GooseDefault::IncreaseRate => self.defaults.increase_rate = Some(value.to_string()),
            GooseDefault::DecreaseRate => self.defaults.decrease_rate = Some(value.to_string()),
            GooseDefault::Host => {
                self.defaults.host = if value.is_empty() {
                    None
                } else {
                    Some(value.to_string())
                }
            }
            GooseDefault::ReportFile => self.defaults.report_file = Some(vec![value.to_string()]),
            GooseDefault::OutputDir => self.defaults.output_dir = Some(value.to_string()),
            GooseDefault::Notes => self.defaults.notes = Some(value.to_string()),
            GooseDefault::BaselineFile => self.defaults.baseline_file = Some(value.to_string()),
            GooseDefault::RequestLog => self.defaults.request_log = Some(value.to_string()),
            GooseDefault::ScenarioLog => self.defaults.scenario_log = Some(value.to_string()),
            GooseDefault::Scenarios => self.defaults.scenarios = Some(value.parse::<Scenarios>()?),
            GooseDefault::TelnetHost => self.defaults.telnet_host = Some(value.to_string()),
            GooseDefault::TestPlan => self.defaults.test_plan = Some(value.parse::<TestPlan>()?),
            GooseDefault::Timeout => self.defaults.timeout = Some(value.to_string()),
            GooseDefault::Threshold => {
                // Refuse an invalid rule here, where the code that set it is known.
                value.parse::<crate::threshold::Threshold>()?;
                self.defaults.threshold.push(value.to_string())
            }
            GooseDefault::TransactionLog => self.defaults.transaction_log = Some(value.to_string()),
            GooseDefault::WebSocketHost => self.defaults.websocket_host = Some(value.to_string()),
            GooseDefault::McpHost => self.defaults.mcp_host = Some(value.to_string()),
            GooseDefault::McpToken => self.defaults.mcp_token = Some(value.to_string()),
            GooseDefault::DashboardHost => self.defaults.dashboard_host = Some(value.to_string()),
            GooseDefault::DashboardAuthToken => {
                self.defaults.dashboard_auth_token = Some(value.to_string())
            }
            // Otherwise display a helpful and explicit error.
            GooseDefault::Users
            | GooseDefault::KeepRuns
            | GooseDefault::IncreaseTime
            | GooseDefault::DecreaseTime
            | GooseDefault::RunTime
            | GooseDefault::ThresholdAbortDelay
            | GooseDefault::Iterations
            | GooseDefault::LogLevel
            | GooseDefault::Quiet
            | GooseDefault::Verbose
            | GooseDefault::ThrottleRequests
            | GooseDefault::TelnetPort
            | GooseDefault::WebSocketPort
            | GooseDefault::McpPort
            | GooseDefault::DashboardPort
            | GooseDefault::DashboardMaxClients
            | GooseDefault::RunningMetrics
            | GooseDefault::Compress => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: value.to_string(),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected usize value, received &str"
                    ),
                });
            }
            GooseDefault::NoResetMetrics
            | GooseDefault::NoMetrics
            | GooseDefault::NoThresholdAbort
            | GooseDefault::NoTransactionMetrics
            | GooseDefault::NoScenarioMetrics
            | GooseDefault::RequestBody
            | GooseDefault::NoPrintMetrics
            | GooseDefault::NoErrorSummary
            | GooseDefault::NoDebugBody
            | GooseDefault::NoTelnet
            | GooseDefault::WebSocket
            | GooseDefault::NoWebSocket
            | GooseDefault::Mcp
            | GooseDefault::McpReadOnly
            | GooseDefault::McpSetHost
            | GooseDefault::NoAutoStart
            | GooseDefault::NoGzip
            | GooseDefault::NoStatusCodes
            | GooseDefault::StickyFollow
            | GooseDefault::DropUnreadBodies
            | GooseDefault::NoGranularData
            | GooseDefault::ReportGraphData
            | GooseDefault::Dashboard
            | GooseDefault::DashboardControl
            | GooseDefault::DashboardNoAuth
            | GooseDefault::NoPercentilesOverTime
            | GooseDefault::AcceptInvalidCerts
            | GooseDefault::Http1Only => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: value.to_string(),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected bool value, received &str"
                    ),
                });
            }
            GooseDefault::DebugFormat
            | GooseDefault::ErrorFormat
            | GooseDefault::TransactionFormat
            | GooseDefault::ScenarioFormat
            | GooseDefault::RequestFormat => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: value.to_string(),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected GooseLogFormat value, received &str"
                    ),
                });
            }
            GooseDefault::CoordinatedOmissionMitigation => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: value.to_string(),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected GooseCoordinatedOmissionMitigation value, received &str"
                    ),
                });
            }
            #[cfg(feature = "pdf-reports")]
            GooseDefault::PdfTimeout => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: value.to_string(),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected usize value, received &str"
                    ),
                });
            }
            #[cfg(feature = "pdf-reports")]
            GooseDefault::PdfScale => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: value.to_string(),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected f64 value, received &str"
                    ),
                });
            }
        }
        Ok(Box::new(self))
    }
}
impl GooseDefaultType<usize> for GooseAttack {
    /// Sets [`GooseDefault`] to a [`usize`] value.
    fn set_default(mut self, key: GooseDefault, value: usize) -> Result<Box<Self>, GooseError> {
        match key {
            GooseDefault::Users => self.defaults.users = Some(value),
            GooseDefault::KeepRuns => self.defaults.keep_runs = Some(value),
            GooseDefault::Compress => {
                self.defaults.compress = Some(std::convert::TryFrom::try_from(value).unwrap_or(u32::MAX))
            }
            GooseDefault::IncreaseTime => self.defaults.increase_time = Some(value),
            GooseDefault::DecreaseTime => self.defaults.decrease_time = Some(value),
            GooseDefault::RunTime => self.defaults.run_time = Some(value),
            GooseDefault::ThresholdAbortDelay => self.defaults.threshold_abort_delay = Some(value),
            GooseDefault::Iterations => self.defaults.iterations = Some(value),
            GooseDefault::RunningMetrics => self.defaults.running_metrics = Some(value),
            GooseDefault::LogLevel => self.defaults.log_level = Some(value as u8),
            GooseDefault::Quiet => self.defaults.quiet = Some(value as u8),
            GooseDefault::Verbose => self.defaults.verbose = Some(value as u8),
            GooseDefault::ThrottleRequests => self.defaults.throttle_requests = Some(value),
            GooseDefault::TelnetPort => self.defaults.telnet_port = Some(value as u16),
            GooseDefault::WebSocketPort => self.defaults.websocket_port = Some(value as u16),
            GooseDefault::McpPort => self.defaults.mcp_port = Some(value as u16),
            GooseDefault::DashboardPort => self.defaults.dashboard_port = Some(value as u16),
            GooseDefault::DashboardMaxClients => {
                self.defaults.dashboard_max_clients = Some(value as u32)
            }
            #[cfg(feature = "pdf-reports")]
            GooseDefault::PdfTimeout => {
                self.defaults.pdf_timeout = Some(value as u64)
            }
            // Otherwise display a helpful and explicit error.
            GooseDefault::DebugLog
            | GooseDefault::ErrorLog
            | GooseDefault::GooseLog
            | GooseDefault::IncreaseRate
            | GooseDefault::DecreaseRate
            | GooseDefault::Host
            | GooseDefault::ReportFile
            | GooseDefault::OutputDir
            | GooseDefault::Notes
            | GooseDefault::BaselineFile
            | GooseDefault::RequestLog
            | GooseDefault::ScenarioLog
            | GooseDefault::Scenarios
            | GooseDefault::TelnetHost
            | GooseDefault::TestPlan
            | GooseDefault::Timeout
            | GooseDefault::Threshold
            | GooseDefault::TransactionLog
            | GooseDefault::WebSocketHost
            | GooseDefault::McpHost
            | GooseDefault::McpToken
            | GooseDefault::DashboardHost
            | GooseDefault::DashboardAuthToken
            => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: format!("{value}"),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected &str value, received usize"
                    ),
                })
            }
            GooseDefault::NoResetMetrics
            | GooseDefault::NoMetrics
            | GooseDefault::NoThresholdAbort
            | GooseDefault::NoTransactionMetrics
            | GooseDefault::NoScenarioMetrics
            | GooseDefault::RequestBody
            | GooseDefault::NoPrintMetrics
            | GooseDefault::NoErrorSummary
            | GooseDefault::NoDebugBody
            | GooseDefault::NoTelnet
            | GooseDefault::WebSocket
            | GooseDefault::NoWebSocket
            | GooseDefault::Mcp
            | GooseDefault::McpReadOnly
            | GooseDefault::McpSetHost
            | GooseDefault::NoAutoStart
            | GooseDefault::NoGzip
            | GooseDefault::NoStatusCodes
            | GooseDefault::StickyFollow
            | GooseDefault::DropUnreadBodies
            | GooseDefault::NoGranularData
            | GooseDefault::ReportGraphData
            | GooseDefault::Dashboard
            | GooseDefault::DashboardControl
            | GooseDefault::DashboardNoAuth
            | GooseDefault::NoPercentilesOverTime
            | GooseDefault::AcceptInvalidCerts
            | GooseDefault::Http1Only => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: format!("{value}"),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected bool value, received usize"
                    ),
                })
            }
            GooseDefault::RequestFormat
            | GooseDefault::DebugFormat
            | GooseDefault::ErrorFormat
            | GooseDefault::ScenarioFormat
            | GooseDefault::TransactionFormat => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: value.to_string(),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected GooseLogFormat value, received usize"
                    ),
                });
            }
            GooseDefault::CoordinatedOmissionMitigation => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: format!("{value:?}"),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value:?}) expected GooseCoordinatedOmissionMitigation value, received usize"
                    ),
                })
            }
            #[cfg(feature = "pdf-reports")]
            GooseDefault::PdfScale => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: value.to_string(),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected f64 value, received usize"
                    ),
                })
            }
        }
        Ok(Box::new(self))
    }
}
impl GooseDefaultType<bool> for GooseAttack {
    /// Sets [`GooseDefault`] to a [`bool`] value.
    fn set_default(mut self, key: GooseDefault, value: bool) -> Result<Box<Self>, GooseError> {
        match key {
            GooseDefault::NoResetMetrics => self.defaults.no_reset_metrics = Some(value),
            GooseDefault::NoMetrics => self.defaults.no_metrics = Some(value),
            GooseDefault::NoThresholdAbort => self.defaults.no_threshold_abort = Some(value),
            GooseDefault::NoTransactionMetrics => {
                self.defaults.no_transaction_metrics = Some(value)
            }
            GooseDefault::NoScenarioMetrics => self.defaults.no_scenario_metrics = Some(value),
            GooseDefault::RequestBody => self.defaults.request_body = Some(value),
            GooseDefault::NoPrintMetrics => self.defaults.no_print_metrics = Some(value),
            GooseDefault::NoErrorSummary => self.defaults.no_error_summary = Some(value),
            GooseDefault::NoDebugBody => self.defaults.no_debug_body = Some(value),
            GooseDefault::NoTelnet => self.defaults.no_telnet = Some(value),
            GooseDefault::WebSocket => self.defaults.websocket = Some(value),
            GooseDefault::NoWebSocket => self.defaults.no_websocket = Some(value),
            GooseDefault::Mcp => self.defaults.mcp = Some(value),
            GooseDefault::McpReadOnly => self.defaults.mcp_read_only = Some(value),
            GooseDefault::McpSetHost => self.defaults.mcp_set_host = Some(value),
            GooseDefault::NoAutoStart => self.defaults.no_autostart = Some(value),
            GooseDefault::NoGzip => self.defaults.no_gzip = Some(value),
            GooseDefault::AcceptInvalidCerts => self.defaults.accept_invalid_certs = Some(value),
            GooseDefault::Http1Only => self.defaults.http1_only = Some(value),
            GooseDefault::NoStatusCodes => self.defaults.no_status_codes = Some(value),
            GooseDefault::StickyFollow => self.defaults.sticky_follow = Some(value),
            GooseDefault::DropUnreadBodies => self.defaults.drop_unread_bodies = Some(value),
            GooseDefault::NoGranularData => self.defaults.no_granular_report = Some(value),
            GooseDefault::ReportGraphData => self.defaults.report_graph_data = Some(value),
            GooseDefault::Dashboard => self.defaults.dashboard = Some(value),
            GooseDefault::DashboardControl => self.defaults.dashboard_control = Some(value),
            GooseDefault::DashboardNoAuth => self.defaults.dashboard_no_auth = Some(value),
            GooseDefault::NoPercentilesOverTime => {
                self.defaults.no_percentiles_over_time = Some(value)
            }
            // Otherwise display a helpful and explicit error.
            GooseDefault::DebugLog
            | GooseDefault::ErrorLog
            | GooseDefault::GooseLog
            | GooseDefault::IncreaseRate
            | GooseDefault::DecreaseRate
            | GooseDefault::Host
            | GooseDefault::ReportFile
            | GooseDefault::OutputDir
            | GooseDefault::Notes
            | GooseDefault::BaselineFile
            | GooseDefault::RequestLog
            | GooseDefault::ScenarioLog
            | GooseDefault::Scenarios
            | GooseDefault::TelnetHost
            | GooseDefault::TestPlan
            | GooseDefault::Timeout
            | GooseDefault::Threshold
            | GooseDefault::TransactionLog
            | GooseDefault::WebSocketHost
            | GooseDefault::McpHost
            | GooseDefault::McpToken
            | GooseDefault::DashboardHost
            | GooseDefault::DashboardAuthToken
            => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: format!("{value}"),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected &str value, received bool"
                    ),
                })
            }
            GooseDefault::Users
            | GooseDefault::KeepRuns
            | GooseDefault::IncreaseTime
            | GooseDefault::DecreaseTime
            | GooseDefault::RunTime
            | GooseDefault::ThresholdAbortDelay
            | GooseDefault::RunningMetrics
            | GooseDefault::Iterations
            | GooseDefault::LogLevel
            | GooseDefault::Quiet
            | GooseDefault::Verbose
            | GooseDefault::ThrottleRequests
            | GooseDefault::TelnetPort
            | GooseDefault::WebSocketPort
            | GooseDefault::McpPort
            | GooseDefault::DashboardPort
            | GooseDefault::DashboardMaxClients
            | GooseDefault::Compress => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: format!("{value}"),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected usize value, received bool"
                    ),
                })
            }
            GooseDefault::RequestFormat
            | GooseDefault::DebugFormat
            | GooseDefault::ErrorFormat
            | GooseDefault::ScenarioFormat
            | GooseDefault::TransactionFormat => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: value.to_string(),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected GooseLogFormat value, received bool"
                    ),
                });
            }
            GooseDefault::CoordinatedOmissionMitigation => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: value.to_string(),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected GooseCoordinatedOmissionMitigation value, received bool"
                    ),
                });
            }
            #[cfg(feature = "pdf-reports")]
            GooseDefault::PdfTimeout => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: value.to_string(),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected usize value, received bool"
                    ),
                });
            }
            #[cfg(feature = "pdf-reports")]
            GooseDefault::PdfScale => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: value.to_string(),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected f64 value, received bool"
                    ),
                });
            }
        }
        Ok(Box::new(self))
    }
}
impl GooseDefaultType<GooseCoordinatedOmissionMitigation> for GooseAttack {
    /// Sets [`GooseDefault`] to a [`GooseCoordinatedOmissionMitigation`] value.
    fn set_default(
        mut self,
        key: GooseDefault,
        value: GooseCoordinatedOmissionMitigation,
    ) -> Result<Box<Self>, GooseError> {
        match key {
            GooseDefault::CoordinatedOmissionMitigation => self.defaults.co_mitigation = Some(value),
            // Otherwise display a helpful and explicit error.
            GooseDefault::NoResetMetrics
            | GooseDefault::NoMetrics
            | GooseDefault::NoThresholdAbort
            | GooseDefault::NoTransactionMetrics
            | GooseDefault::NoScenarioMetrics
            | GooseDefault::RequestBody
            | GooseDefault::NoPrintMetrics
            | GooseDefault::NoErrorSummary
            | GooseDefault::NoDebugBody
            | GooseDefault::NoTelnet
            | GooseDefault::WebSocket
            | GooseDefault::NoWebSocket
            | GooseDefault::Mcp
            | GooseDefault::McpReadOnly
            | GooseDefault::McpSetHost
            | GooseDefault::NoAutoStart
            | GooseDefault::NoGzip
            | GooseDefault::NoStatusCodes
            | GooseDefault::StickyFollow
            | GooseDefault::DropUnreadBodies
            | GooseDefault::NoGranularData
            | GooseDefault::ReportGraphData
            | GooseDefault::Dashboard
            | GooseDefault::DashboardControl
            | GooseDefault::DashboardNoAuth
            | GooseDefault::NoPercentilesOverTime
            | GooseDefault::AcceptInvalidCerts
            | GooseDefault::Http1Only
            => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: format!("{value:?}"),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value:?}) expected bool value, received GooseCoordinatedOmissionMitigation"
                    ),
                })
            }
            // Otherwise display a helpful and explicit error.
            GooseDefault::DebugLog
            | GooseDefault::ErrorLog
            | GooseDefault::GooseLog
            | GooseDefault::IncreaseRate
            | GooseDefault::DecreaseRate
            | GooseDefault::Host
            | GooseDefault::ReportFile
            | GooseDefault::OutputDir
            | GooseDefault::Notes
            | GooseDefault::BaselineFile
            | GooseDefault::RequestLog
            | GooseDefault::ScenarioLog
            | GooseDefault::Scenarios
            | GooseDefault::TelnetHost
            | GooseDefault::TestPlan
            | GooseDefault::Timeout
            | GooseDefault::Threshold
            | GooseDefault::TransactionLog
            | GooseDefault::WebSocketHost
            | GooseDefault::McpHost
            | GooseDefault::McpToken
            | GooseDefault::DashboardHost
            | GooseDefault::DashboardAuthToken
            => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: format!("{value:?}"),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value:?}) expected &str value, received GooseCoordinatedOmissionMitigation"
                    ),
                })
            }
            GooseDefault::Users
            | GooseDefault::KeepRuns
            | GooseDefault::IncreaseTime
            | GooseDefault::DecreaseTime
            | GooseDefault::RunTime
            | GooseDefault::ThresholdAbortDelay
            | GooseDefault::RunningMetrics
            | GooseDefault::Iterations
            | GooseDefault::LogLevel
            | GooseDefault::Quiet
            | GooseDefault::Verbose
            | GooseDefault::ThrottleRequests
            | GooseDefault::TelnetPort
            | GooseDefault::WebSocketPort
            | GooseDefault::McpPort
            | GooseDefault::DashboardPort
            | GooseDefault::DashboardMaxClients
            | GooseDefault::Compress => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: format!("{value:?}"),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value:?}) expected usize value, received GooseCoordinatedOmissionMitigation"
                    ),
                })
            }
            GooseDefault::RequestFormat
            | GooseDefault::DebugFormat
            | GooseDefault::ErrorFormat
            | GooseDefault::ScenarioFormat
            | GooseDefault::TransactionFormat => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: format!("{value:?}"),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value:?}) expected GooseLogFormat value, received GooseCoordinatedOmissionMitigation"
                    ),
                })
            }
            #[cfg(feature = "pdf-reports")]
            GooseDefault::PdfTimeout => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: format!("{value:?}"),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value:?}) expected usize value, received GooseCoordinatedOmissionMitigation"
                    ),
                });
            }
            #[cfg(feature = "pdf-reports")]
            GooseDefault::PdfScale => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: format!("{value:?}"),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value:?}) expected f64 value, received GooseCoordinatedOmissionMitigation"
                    ),
                });
            }
        }
        Ok(Box::new(self))
    }
}
impl GooseDefaultType<GooseLogFormat> for GooseAttack {
    /// Sets [`GooseDefault`] to a [`GooseLogFormat`] value.
    fn set_default(
        mut self,
        key: GooseDefault,
        value: GooseLogFormat,
    ) -> Result<Box<Self>, GooseError> {
        match key {
            GooseDefault::RequestFormat => self.defaults.request_format = Some(value),
            GooseDefault::DebugFormat => self.defaults.debug_format = Some(value),
            GooseDefault::ErrorFormat => self.defaults.error_format = Some(value),
            GooseDefault::TransactionFormat => self.defaults.transaction_format = Some(value),
            GooseDefault::ScenarioFormat => self.defaults.scenario_format = Some(value),
            // Otherwise display a helpful and explicit error.
            GooseDefault::NoResetMetrics
            | GooseDefault::NoMetrics
            | GooseDefault::NoThresholdAbort
            | GooseDefault::NoTransactionMetrics
            | GooseDefault::NoScenarioMetrics
            | GooseDefault::RequestBody
            | GooseDefault::NoPrintMetrics
            | GooseDefault::NoErrorSummary
            | GooseDefault::NoDebugBody
            | GooseDefault::NoTelnet
            | GooseDefault::WebSocket
            | GooseDefault::NoWebSocket
            | GooseDefault::Mcp
            | GooseDefault::McpReadOnly
            | GooseDefault::McpSetHost
            | GooseDefault::NoAutoStart
            | GooseDefault::NoGzip
            | GooseDefault::NoStatusCodes
            | GooseDefault::StickyFollow
            | GooseDefault::DropUnreadBodies
            | GooseDefault::NoGranularData
            | GooseDefault::ReportGraphData
            | GooseDefault::Dashboard
            | GooseDefault::DashboardControl
            | GooseDefault::DashboardNoAuth
            | GooseDefault::NoPercentilesOverTime
            | GooseDefault::AcceptInvalidCerts
            | GooseDefault::Http1Only
            => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: format!("{value:?}"),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value:?}) expected bool value, received GooseLogFormat"
                    ),
                })
            }
            // Otherwise display a helpful and explicit error.
            GooseDefault::DebugLog
            | GooseDefault::ErrorLog
            | GooseDefault::GooseLog
            | GooseDefault::IncreaseRate
            | GooseDefault::DecreaseRate
            | GooseDefault::Host
            | GooseDefault::ReportFile
            | GooseDefault::OutputDir
            | GooseDefault::Notes
            | GooseDefault::BaselineFile
            | GooseDefault::RequestLog
            | GooseDefault::ScenarioLog
            | GooseDefault::Scenarios
            | GooseDefault::TelnetHost
            | GooseDefault::TestPlan
            | GooseDefault::Timeout
            | GooseDefault::Threshold
            | GooseDefault::TransactionLog
            | GooseDefault::WebSocketHost
            | GooseDefault::McpHost
            | GooseDefault::McpToken
            | GooseDefault::DashboardHost
            | GooseDefault::DashboardAuthToken
            => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: format!("{value:?}"),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value:?}) expected &str value, received GooseLogFormat"
                    ),
                })
            }
            GooseDefault::Users
            | GooseDefault::KeepRuns
            | GooseDefault::IncreaseTime
            | GooseDefault::DecreaseTime
            | GooseDefault::RunTime
            | GooseDefault::ThresholdAbortDelay
            | GooseDefault::RunningMetrics
            | GooseDefault::Iterations
            | GooseDefault::LogLevel
            | GooseDefault::Quiet
            | GooseDefault::Verbose
            | GooseDefault::ThrottleRequests
            | GooseDefault::TelnetPort
            | GooseDefault::WebSocketPort
            | GooseDefault::McpPort
            | GooseDefault::DashboardPort
            | GooseDefault::DashboardMaxClients
            | GooseDefault::Compress => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: format!("{value:?}"),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value:?}) expected usize value, received GooseLogFormat"
                    ),
                })
            }
            GooseDefault::CoordinatedOmissionMitigation => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: format!("{value:?}"),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value:?}) expected GooseCoordinatedOmissionMitigation value, received GooseLogFormat"
                    ),
                })
            }
            #[cfg(feature = "pdf-reports")]
            GooseDefault::PdfTimeout => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: format!("{value:?}"),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value:?}) expected usize value, received GooseLogFormat"
                    ),
                });
            }
            #[cfg(feature = "pdf-reports")]
            GooseDefault::PdfScale => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: format!("{value:?}"),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value:?}) expected f64 value, received GooseLogFormat"
                    ),
                });
            }
        }
        Ok(Box::new(self))
    }
}
#[cfg(feature = "pdf-reports")]
impl GooseDefaultType<f64> for GooseAttack {
    /// Sets [`GooseDefault`] to a [`f64`] value.
    fn set_default(mut self, key: GooseDefault, value: f64) -> Result<Box<Self>, GooseError> {
        match key {
            GooseDefault::PdfScale => self.defaults.pdf_scale = Some(value),
            // Otherwise display a helpful and explicit error.
            GooseDefault::DebugLog
            | GooseDefault::ErrorLog
            | GooseDefault::GooseLog
            | GooseDefault::IncreaseRate
            | GooseDefault::DecreaseRate
            | GooseDefault::Host
            | GooseDefault::ReportFile
            | GooseDefault::OutputDir
            | GooseDefault::Notes
            | GooseDefault::BaselineFile
            | GooseDefault::RequestLog
            | GooseDefault::ScenarioLog
            | GooseDefault::Scenarios
            | GooseDefault::TelnetHost
            | GooseDefault::TestPlan
            | GooseDefault::Timeout
            | GooseDefault::Threshold
            | GooseDefault::TransactionLog
            | GooseDefault::WebSocketHost
            | GooseDefault::McpHost
            | GooseDefault::McpToken
            | GooseDefault::DashboardHost
            | GooseDefault::DashboardAuthToken => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: value.to_string(),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected &str value, received f64"
                    ),
                });
            }
            GooseDefault::Users
            | GooseDefault::KeepRuns
            | GooseDefault::IncreaseTime
            | GooseDefault::DecreaseTime
            | GooseDefault::RunTime
            | GooseDefault::ThresholdAbortDelay
            | GooseDefault::Iterations
            | GooseDefault::RunningMetrics
            | GooseDefault::LogLevel
            | GooseDefault::Quiet
            | GooseDefault::Verbose
            | GooseDefault::ThrottleRequests
            | GooseDefault::TelnetPort
            | GooseDefault::WebSocketPort
            | GooseDefault::McpPort
            | GooseDefault::DashboardPort
            | GooseDefault::DashboardMaxClients
            | GooseDefault::PdfTimeout
            | GooseDefault::Compress => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: value.to_string(),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected usize value, received f64"
                    ),
                });
            }
            GooseDefault::NoResetMetrics
            | GooseDefault::NoMetrics
            | GooseDefault::NoThresholdAbort
            | GooseDefault::NoTransactionMetrics
            | GooseDefault::NoScenarioMetrics
            | GooseDefault::RequestBody
            | GooseDefault::NoPrintMetrics
            | GooseDefault::NoErrorSummary
            | GooseDefault::NoDebugBody
            | GooseDefault::NoTelnet
            | GooseDefault::WebSocket
            | GooseDefault::NoWebSocket
            | GooseDefault::Mcp
            | GooseDefault::McpReadOnly
            | GooseDefault::McpSetHost
            | GooseDefault::NoAutoStart
            | GooseDefault::NoGzip
            | GooseDefault::NoStatusCodes
            | GooseDefault::StickyFollow
            | GooseDefault::DropUnreadBodies
            | GooseDefault::NoGranularData
            | GooseDefault::ReportGraphData
            | GooseDefault::Dashboard
            | GooseDefault::DashboardControl
            | GooseDefault::DashboardNoAuth
            | GooseDefault::NoPercentilesOverTime
            | GooseDefault::AcceptInvalidCerts
            | GooseDefault::Http1Only => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: value.to_string(),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected bool value, received f64"
                    ),
                });
            }
            GooseDefault::RequestFormat
            | GooseDefault::DebugFormat
            | GooseDefault::ErrorFormat
            | GooseDefault::ScenarioFormat
            | GooseDefault::TransactionFormat => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: value.to_string(),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected GooseLogFormat value, received f64"
                    ),
                });
            }
            GooseDefault::CoordinatedOmissionMitigation => {
                return Err(GooseError::InvalidOption {
                    option: format!("GooseDefault::{key:?}"),
                    value: value.to_string(),
                    detail: format!(
                        "set_default(GooseDefault::{key:?}, {value}) expected GooseCoordinatedOmissionMitigation value, received f64"
                    ),
                });
            }
        }
        Ok(Box::new(self))
    }
}

/// One dashboard configuration the tests run every layer over: its flags, and
/// the words its startup refusal names, `None` when it starts.
#[cfg(all(test, feature = "dashboard"))]
pub(crate) struct DashboardRow {
    pub(crate) name: &'static str,
    pub(crate) args: &'static [&'static str],
    pub(crate) refusal: Option<&'static [&'static str]>,
}

/// The token the token rows set.
#[cfg(all(test, feature = "dashboard"))]
pub(crate) const DASHBOARD_ROW_TOKEN: &str = "s3cret";

/// The dashboard configuration matrix, shared by the configuration tests and
/// the HTTP tests in `src/dashboard.rs`.
#[cfg(all(test, feature = "dashboard"))]
pub(crate) const DASHBOARD_ROWS: &[DashboardRow] = &[
    DashboardRow {
        name: "R1",
        args: &["--dashboard"],
        refusal: None,
    },
    DashboardRow {
        name: "R2",
        args: &["--dashboard", "--dashboard-auth-token", DASHBOARD_ROW_TOKEN],
        refusal: None,
    },
    DashboardRow {
        name: "R3",
        args: &[
            "--dashboard",
            "--dashboard-control",
            "--dashboard-auth-token",
            DASHBOARD_ROW_TOKEN,
        ],
        refusal: None,
    },
    DashboardRow {
        name: "R4",
        args: &["--dashboard", "--dashboard-control", "--dashboard-no-auth"],
        refusal: None,
    },
    DashboardRow {
        name: "R5",
        args: &["--dashboard", "--dashboard-no-auth"],
        refusal: None,
    },
    DashboardRow {
        name: "R6",
        args: &[
            "--dashboard",
            "--dashboard-control",
            "--dashboard-no-auth",
            "--dashboard-host",
            "0.0.0.0",
        ],
        refusal: None,
    },
    DashboardRow {
        name: "R7",
        args: &[
            "--dashboard",
            "--dashboard-no-auth",
            "--dashboard-auth-token",
            DASHBOARD_ROW_TOKEN,
        ],
        refusal: Some(&["--dashboard-no-auth", "--dashboard-auth-token"]),
    },
    DashboardRow {
        name: "R8",
        args: &["--dashboard-no-auth"],
        refusal: Some(&["--dashboard-no-auth", "requires", "--dashboard)"]),
    },
    DashboardRow {
        name: "R9",
        args: &["--dashboard", "--dashboard-control"],
        refusal: Some(&["--dashboard-control", "--dashboard-auth-token"]),
    },
    DashboardRow {
        name: "R10",
        args: &["--dashboard", "--dashboard-host", "0.0.0.0"],
        refusal: Some(&["0.0.0.0", "--dashboard-auth-token"]),
    },
    DashboardRow {
        name: "R11",
        args: &[
            "--dashboard",
            "--dashboard-control",
            "--dashboard-auth-token",
            DASHBOARD_ROW_TOKEN,
            "--dashboard-host",
            "0.0.0.0",
        ],
        refusal: None,
    },
];

/// A row's configuration, parsed from its flags and configured as a run does.
#[cfg(all(test, feature = "dashboard"))]
pub(crate) fn dashboard_row_configuration(row: &DashboardRow) -> GooseConfiguration {
    let mut configuration = GooseConfiguration::parse_args_default(row.args)
        .unwrap_or_else(|e| panic!("{}: {:?}", row.name, e));
    configuration
        .configure(&GooseDefaults::default())
        .unwrap_or_else(|e| panic!("{}: {:?}", row.name, e));
    configuration
}

/// Returns true if `host` is a loopback bind address for dashboard auth policy.
///
/// Accepts `localhost` (case-insensitive, no DNS lookup), IPv4 loopback
/// (`127.0.0.0/8`), and IPv6 loopback (`::1`, with optional brackets).
/// Unspecified addresses (`0.0.0.0`, `::`) and unparseable hostnames are
/// treated as non-loopback.
pub(crate) fn is_loopback_bind(host: &str) -> bool {
    let host = host.trim();
    // Special-case common hostname; DNS is not consulted.
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    // Strip IPv6 brackets if present: "[::1]" -> "::1"
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        // Unparseable hostnames (e.g. "my-loadgen.local") are NOT loopback.
        Err(_) => false,
    }
}

/// The MCP Controller's token: `--mcp-token` (`flag`), then the
/// [`MCP_TOKEN_ENV`] environment variable (`env`), then
/// [`GooseDefault::McpToken`] (`default`). An empty `--mcp-token` sets no
/// token, as it always has; an empty variable is as if it were unset.
fn chosen_mcp_token(
    flag: Option<String>,
    env: Option<String>,
    default: Option<String>,
) -> Option<String> {
    flag.or(env.filter(|token| !token.is_empty())).or(default)
}

/// Used internally to configure [`GooseConfiguration`] values based on precedence rules.
#[derive(Debug, Clone)]
pub(crate) struct GooseValue<'a, T> {
    /// The optional value to set.
    pub(crate) value: Option<T>,
    /// Filter using this value if true.
    pub(crate) filter: bool,
    /// An optional INFO level Goose log message.
    pub(crate) message: &'a str,
}

impl GooseConfiguration {
    /// The first value in `values` that is set and not filtered out, in order of
    /// precedence, logging it at info level when it has a `message`.
    pub(crate) fn get_value<T: std::fmt::Debug>(&self, values: Vec<GooseValue<T>>) -> Option<T> {
        values
            .into_iter()
            .filter(|value| !value.filter)
            .find_map(|value| {
                let v = value.value?;
                if !value.message.is_empty() {
                    // A bare output flag reads as the run's folder, not as
                    // the value Goose keeps for it.
                    let shown = format!("{v:?}").replace(
                        &format!("{RUN_FOLDER:?}"),
                        &format!("{:?}", shown_path(RUN_FOLDER)),
                    );
                    info!("{} = {}", value.message, shown);
                }
                Some(v)
            })
    }
}

/// The seconds in time span option `option`, refused when the span is too long
/// for a `usize` in milliseconds, has a digit of another script before a unit,
/// or is not a time span all the way through, naming which.
pub(crate) fn timespan(option: &str, value: &str) -> Result<usize, GooseError> {
    util::timespan_seconds(value).map_err(|e| GooseError::InvalidOption {
        option: format!("`configuration.{option}`"),
        value: value.to_string(),
        detail: match e {
            util::SpanError::TooLong => format!("`configuration.{option}` is too long."),
            util::SpanError::ForeignDigit => {
                format!("`configuration.{option}` must use the ASCII digits 0 to 9.")
            }
            util::SpanError::Invalid => format!(
                "`configuration.{option}` must be whole seconds, or hours, minutes and seconds in that order, such as 90, 90s or 1h2m3s."
            ),
        },
    })
}

/// A `--timeout` of `seconds` in whole milliseconds, rounded to the nearest, or `None`
/// when it is below zero. `seconds` is an `f64`, which keeps the millisecond of any
/// timeout up to about 285,000 years; an `f32` loses it above about 4.5 hours.
fn timeout_millis(seconds: f64) -> Option<u64> {
    let millis = (seconds * 1_000.0).round();
    // `as` saturates, so a timeout too long for a `u64` of milliseconds is the
    // longest there is.
    (millis >= 0.0).then_some(millis as u64)
}

/// The value of an optional string option, `None` when it is not set or is empty.
fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|value| !value.is_empty())
}

/// An output flag's value as error messages and a Controller's `config` and
/// `config-json` show it: `(the run's folder)` for [`RUN_FOLDER`], else the
/// value itself.
fn shown_path(value: &str) -> String {
    if value == RUN_FOLDER {
        "(the run's folder)".to_string()
    } else {
        value.to_string()
    }
}

/// The seconds in an optional time span option, 0 when it is not set. A span that
/// [`GooseConfiguration::configure`] would refuse is also 0.
fn seconds(value: &Option<String>) -> usize {
    value
        .as_deref()
        .and_then(|value| util::timespan_seconds(value).ok())
        .unwrap_or_default()
}

/// The number in option `option`, refused when `value` is not a finite number:
/// `NaN`, `inf` and `infinity` parse as floats, but are not numbers a rate or a
/// timeout can use, and the Controllers refuse them too.
fn number(option: &str, value: &str) -> Result<f64, GooseError> {
    value
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite())
        .ok_or_else(|| GooseError::InvalidOption {
            option: format!("`configuration.{option}`"),
            value: value.to_string(),
            detail: format!("`configuration.{option}` must be a number."),
        })
}

/// The number in optional option `option`, as [`number`].
fn optional_number(option: &str, value: Option<&str>) -> Result<Option<f64>, GooseError> {
    value.map(|value| number(option, value)).transpose()
}

impl GooseConfiguration {
    /// Implement precedence rules for all [`GooseConfiguration`] values.
    ///
    /// Fails when a time span is too long.
    pub(crate) fn configure(&mut self, defaults: &GooseDefaults) -> Result<(), GooseError> {
        self.configure_with_env(defaults, |name| std::env::var(name).ok())
    }

    /// [`GooseConfiguration::configure`], reading the MCP token's environment
    /// variable through `env`, so a test can give it a value without setting
    /// one in its process.
    pub(crate) fn configure_with_env(
        &mut self,
        defaults: &GooseDefaults,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<(), GooseError> {
        #[cfg(feature = "gaggle")]
        self.configure_gaggle();

        // Configure `quiet`.
        self.quiet = self
            .get_value(vec![
                // Use --quiet if set.
                GooseValue {
                    value: Some(self.quiet),
                    filter: self.quiet == 0,
                    message: "",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.quiet,
                    filter: defaults.quiet.is_none(),
                    message: "",
                },
            ])
            .unwrap_or(0);

        // Configure `verbose`.
        self.verbose = self
            .get_value(vec![
                // Use --verbose if set.
                GooseValue {
                    value: Some(self.verbose),
                    filter: self.verbose == 0,
                    message: "",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.verbose,
                    filter: defaults.verbose.is_none(),
                    message: "",
                },
            ])
            .unwrap_or(0);

        // Configure `log_level`.
        self.log_level = self
            .get_value(vec![
                // Use --log-level if set.
                GooseValue {
                    value: Some(self.log_level),
                    filter: self.log_level == 0,
                    message: "",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.log_level,
                    filter: defaults.log_level.is_none(),
                    message: "",
                },
            ])
            .unwrap_or(0);

        // Configure `goose_log`.
        self.goose_log = self.get_value(vec![
            // Use --goose-log if set.
            GooseValue {
                value: self.goose_log.clone(),
                filter: self.goose_log.is_none(),
                message: "",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.goose_log.clone(),
                filter: defaults.goose_log.is_none(),
                message: "",
            },
        ]);

        // Configure `compress` before the Goose logger, which gzips at its level.
        self.compress = self.get_value(vec![
            // Use --compress if set.
            GooseValue {
                value: self.compress,
                filter: self.compress.is_none(),
                message: "compress",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.compress,
                filter: defaults.compress.is_none(),
                message: "compress",
            },
        ]);

        // Initialize the Goose logger.
        self.initialize_goose_logger();

        // Configure loggers.
        self.configure_loggers(defaults);

        // Configure `test_plan` before `users` so users doesn't get assigned a default when using a test plan.
        self.test_plan = self.get_value(vec![
            // Use --test-plan if set.
            GooseValue {
                value: self.test_plan.clone(),
                filter: self.test_plan.is_none(),
                message: "test_plan",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.test_plan.clone(),
                filter: defaults.test_plan.is_none(),
                message: "test_plan",
            },
        ]);

        // Determine how many CPUs are available.
        let default_users = match std::thread::available_parallelism() {
            Ok(ap) => Some(ap.get()),
            Err(e) => {
                // Default to 1 user if unable to detect number of CPUs.
                info!("failed to detect available_parallelism: {e}");
                Some(1)
            }
        };

        // Configure `users`.
        self.users = self.get_value(vec![
            // Use --users if set.
            GooseValue {
                value: self.users,
                filter: false,
                message: "users",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.users,
                filter: defaults.users.is_none(),
                message: "users",
            },
            // Otherwise use detected number of CPUs, except on a Gaggle worker,
            // whose manager gives its users.
            GooseValue {
                value: default_users,
                filter: self.test_plan.is_some() || self.is_worker(),
                message: "users defaulted to number of CPUs",
            },
        ]);

        // Configure `increase_time`.
        let increase_time = self
            .increase_time
            .as_deref()
            .map(|value| timespan("increase_time", value))
            .transpose()?;
        self.increase_time = self
            .get_value(vec![
                // Use --increase-time if set.
                GooseValue {
                    value: increase_time,
                    filter: increase_time.is_none(),
                    message: "increase_time",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.increase_time,
                    filter: defaults.increase_time.is_none(),
                    message: "increase_time",
                },
            ])
            .map(|v| v.to_string());

        // Configure `decrease_time`.
        let decrease_time = self
            .decrease_time
            .as_deref()
            .map(|value| timespan("decrease_time", value))
            .transpose()?;
        self.decrease_time = self
            .get_value(vec![
                // Use --decrease-time if set.
                GooseValue {
                    value: decrease_time,
                    filter: decrease_time.is_none(),
                    message: "decrease_time",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.decrease_time,
                    filter: defaults.decrease_time.is_none(),
                    message: "decrease_time",
                },
            ])
            .map(|v| v.to_string());

        // Configure `run_time`.
        let run_time = self
            .run_time
            .as_deref()
            .map(|value| timespan("run_time", value))
            .transpose()?;
        self.run_time = self
            .get_value(vec![
                // Use --run-time if set.
                GooseValue {
                    value: run_time,
                    filter: run_time.is_none(),
                    message: "run_time",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.run_time,
                    filter: defaults.run_time.is_none(),
                    message: "run_time",
                },
            ])
            .map(|v| v.to_string());

        // Configure `increase_rate`.
        let increase_rate = optional_number("increase_rate", self.increase_rate.as_deref())?;
        let default_increase_rate =
            optional_number("increase_rate", defaults.increase_rate.as_deref())?;
        self.increase_rate = self
            .get_value(vec![
                // Use --increase-rate if set.
                GooseValue {
                    value: increase_rate,
                    filter: increase_rate.is_none(),
                    message: "increase_rate",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: default_increase_rate,
                    filter: default_increase_rate.is_none(),
                    message: "increase_rate",
                },
            ])
            .map(|v| v.to_string());

        // Configure `decrease_rate`.
        let decrease_rate = optional_number("decrease_rate", self.decrease_rate.as_deref())?;
        let default_decrease_rate =
            optional_number("decrease_rate", defaults.decrease_rate.as_deref())?;
        self.decrease_rate = self
            .get_value(vec![
                // Use --decrease-rate if set.
                GooseValue {
                    value: decrease_rate,
                    filter: decrease_rate.is_none(),
                    message: "decrease_rate",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: default_decrease_rate,
                    filter: default_decrease_rate.is_none(),
                    message: "decrease_rate",
                },
            ])
            .map(|v| v.to_string());

        // Configure `timeout`.
        let timeout = optional_number("timeout", self.timeout.as_deref())?;
        let default_timeout = optional_number("timeout", defaults.timeout.as_deref())?;
        self.timeout = self
            .get_value(vec![
                // Use --timeout if set.
                GooseValue {
                    value: timeout,
                    filter: timeout.is_none(),
                    message: "timeout",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: default_timeout,
                    filter: default_timeout.is_none(),
                    message: "timeout",
                },
            ])
            .map(|v| v.to_string());

        // Configure `running_metrics`.
        self.running_metrics = self.get_value(vec![
            // Use --running-metrics if set.
            GooseValue {
                value: self.running_metrics,
                filter: self.running_metrics.is_none(),
                message: "running_metrics",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.running_metrics,
                filter: defaults.running_metrics.is_none(),
                message: "running_metrics",
            },
        ]);

        // Configure `no_reset_metrics`.
        self.no_reset_metrics = self
            .get_value(vec![
                // Use --no-reset-metrics if set.
                GooseValue {
                    value: Some(self.no_reset_metrics),
                    filter: !self.no_reset_metrics,
                    message: "no_reset_metrics",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.no_reset_metrics,
                    filter: defaults.no_reset_metrics.is_none(),
                    message: "no_reset_metrics",
                },
            ])
            .unwrap_or(false);

        // Configure `no_metrics`.
        self.no_metrics = self
            .get_value(vec![
                // Use --no-metrics if set.
                GooseValue {
                    value: Some(self.no_metrics),
                    filter: !self.no_metrics,
                    message: "no_metrics",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.no_metrics,
                    filter: defaults.no_metrics.is_none(),
                    message: "no_metrics",
                },
            ])
            .unwrap_or(false);

        // Configure `no_transaction_metrics`.
        self.no_transaction_metrics = self
            .get_value(vec![
                // Use --no-transaction-metrics if set.
                GooseValue {
                    value: Some(self.no_transaction_metrics),
                    filter: !self.no_transaction_metrics,
                    message: "no_transaction_metrics",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.no_transaction_metrics,
                    filter: defaults.no_transaction_metrics.is_none(),
                    message: "no_transaction_metrics",
                },
            ])
            .unwrap_or(false);

        // Configure `no_scenario_metrics`.
        self.no_scenario_metrics = self
            .get_value(vec![
                // Use --no-scenario-metrics if set.
                GooseValue {
                    value: Some(self.no_scenario_metrics),
                    filter: !self.no_scenario_metrics,
                    message: "no_scenario_metrics",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.no_scenario_metrics,
                    filter: defaults.no_scenario_metrics.is_none(),
                    message: "no_scenario_metrics",
                },
            ])
            .unwrap_or(false);

        // Configure `no_print_metrics`.
        self.no_print_metrics = self
            .get_value(vec![
                // Use --no-print-metrics if set.
                GooseValue {
                    value: Some(self.no_print_metrics),
                    filter: !self.no_print_metrics,
                    message: "no_print_metrics",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.no_print_metrics,
                    filter: defaults.no_print_metrics.is_none(),
                    message: "no_print_metrics",
                },
            ])
            .unwrap_or(false);

        // Configure `no_error_summary`.
        self.no_error_summary = self
            .get_value(vec![
                // Use --no-error-summary if set.
                GooseValue {
                    value: Some(self.no_error_summary),
                    filter: !self.no_error_summary,
                    message: "no_error_summary",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.no_error_summary,
                    filter: defaults.no_error_summary.is_none(),
                    message: "no_error_summary",
                },
            ])
            .unwrap_or(false);

        // Configure `report_file`.
        self.report_file = self
            .get_value(vec![
                // Use --report-file if set.
                GooseValue {
                    value: Some(self.report_file.clone()),
                    filter: self.report_file.is_empty(),
                    message: "report_file",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.report_file.clone(),
                    filter: defaults.report_file.is_none(),
                    message: "report_file",
                },
            ])
            .unwrap_or_default();

        // Configure `output_dir`.
        self.output_dir = self.get_value(vec![
            // Use --output-dir if set.
            GooseValue {
                value: self.output_dir.clone(),
                filter: self.output_dir.is_none(),
                message: "output_dir",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.output_dir.clone(),
                filter: defaults.output_dir.is_none(),
                message: "output_dir",
            },
        ]);

        self.keep_runs = self.get_value(vec![
            GooseValue {
                value: self.keep_runs,
                filter: self.keep_runs.is_none(),
                message: "keep_runs",
            },
            GooseValue {
                value: defaults.keep_runs,
                filter: defaults.keep_runs.is_none(),
                message: "keep_runs",
            },
        ]);

        // Configure `notes`.
        self.notes = self.get_value(vec![
            // Use --notes if set.
            GooseValue {
                value: self.notes.clone(),
                filter: self.notes.is_none(),
                message: "notes",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.notes.clone(),
                // A rendered report keeps the notes of the JSON report it reads.
                filter: defaults.notes.is_none() || self.render_report().is_some(),
                message: "notes",
            },
        ]);

        // Configure `report_graph_data`.
        self.report_graph_data = self
            .get_value(vec![
                // Use --report-graph-data if set.
                GooseValue {
                    value: Some(self.report_graph_data),
                    filter: !self.report_graph_data,
                    message: "report_graph_data",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.report_graph_data,
                    // A rendered report keeps the graph data of the JSON report it reads.
                    filter: defaults.report_graph_data.is_none() || self.render_report().is_some(),
                    message: "report_graph_data",
                },
            ])
            .unwrap_or(false);

        // Configure `baseline_file`.
        self.baseline_file = self.get_value(vec![
            // Use --baseline-file if set.
            GooseValue {
                value: self.baseline_file.clone(),
                filter: self.baseline_file.is_none(),
                message: "baseline_file",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.baseline_file.clone(),
                filter: defaults.baseline_file.is_none(),
                message: "baseline_file",
            },
        ]);

        // Configure `no_granular_report`.
        self.no_granular_report = self
            .get_value(vec![
                // Use --no-granular-report if set.
                GooseValue {
                    value: Some(self.no_granular_report),
                    filter: !self.no_granular_report,
                    message: "no_granular_report",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.no_granular_report,
                    filter: defaults.no_granular_report.is_none(),
                    message: "no_granular_report",
                },
            ])
            .unwrap_or(false);

        // Configure `iterations`.
        self.iterations = self.get_value(vec![
            // Use --iterations if set.
            GooseValue {
                value: self.iterations,
                filter: self.iterations.is_none(),
                message: "iterations",
            },
            // Use GooseDefault if not already set.
            GooseValue {
                value: defaults.iterations,
                filter: defaults.iterations.is_none(),
                message: "iterations",
            },
        ]);

        // Configure `scenarios`.
        self.scenarios = self.get_value(vec![
            // Use --scenarios if set.
            GooseValue {
                value: self.scenarios.clone(),
                filter: self.scenarios.is_none(),
                message: "scenarios",
            },
            // Use GooseDefault if not already set.
            GooseValue {
                value: defaults.scenarios.clone(),
                filter: defaults.scenarios.is_none(),
                message: "scenarios",
            },
        ]);

        // Configure `no_debug_body`.
        self.no_debug_body = self
            .get_value(vec![
                // Use --no-debug-body if set.
                GooseValue {
                    value: Some(self.no_debug_body),
                    filter: !self.no_debug_body,
                    message: "no_debug_body",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.no_debug_body,
                    filter: defaults.no_debug_body.is_none(),
                    message: "no_debug_body",
                },
            ])
            .unwrap_or(false);

        // Configure `no_status_codes`.
        self.no_status_codes = self
            .get_value(vec![
                // Use --no-status-codes if set.
                GooseValue {
                    value: Some(self.no_status_codes),
                    filter: !self.no_status_codes,
                    message: "no_status_codes",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.no_status_codes,
                    filter: defaults.no_status_codes.is_none(),
                    message: "no_status_codes",
                },
            ])
            .unwrap_or(false);

        // Configure `no_telnet`.
        self.no_telnet = self
            .get_value(vec![
                // Use --no-telnet if set.
                GooseValue {
                    value: Some(self.no_telnet),
                    filter: !self.no_telnet,
                    message: "no_telnet",
                },
                // Use default if --no-telnet hasn't been set.
                GooseValue {
                    value: defaults.no_telnet,
                    filter: defaults.no_telnet.is_none(),
                    message: "",
                },
            ])
            .unwrap_or(false);

        // Configure `websocket`.
        self.websocket = self
            .get_value(vec![
                // Use --websocket if set.
                GooseValue {
                    value: Some(self.websocket),
                    filter: !self.websocket,
                    message: "websocket",
                },
                // Use default if --websocket hasn't been set.
                GooseValue {
                    value: defaults.websocket,
                    filter: defaults.websocket.is_none(),
                    message: "",
                },
            ])
            .unwrap_or(false);

        // Configure `no_websocket`, which only warns now the WebSocket Controller is
        // off by default.
        self.no_websocket = self
            .get_value(vec![
                // Use --no-websocket if set.
                GooseValue {
                    value: Some(self.no_websocket),
                    filter: !self.no_websocket,
                    message: "no_websocket",
                },
                // Use default if --no-websocket hasn't been set.
                GooseValue {
                    value: defaults.no_websocket,
                    filter: defaults.no_websocket.is_none(),
                    message: "",
                },
            ])
            .unwrap_or(false);

        // Configure `telnet_host` and `telnet_port`, with their built in defaults
        // when the telnet Controller is enabled.
        self.telnet_host = self.get_value(vec![
            // Use --telnet-host if set.
            GooseValue {
                value: self.telnet_host.clone(),
                filter: self.telnet_host.is_none(),
                message: "",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.telnet_host.clone(),
                filter: defaults.telnet_host.is_none(),
                message: "",
            },
            // Otherwise use the built in default.
            GooseValue {
                value: Some(DEFAULT_CONTROLLER_HOST.to_string()),
                filter: self.no_telnet,
                message: "",
            },
        ]);
        self.telnet_port = self.get_value(vec![
            // Use --telnet-port if set.
            GooseValue {
                value: self.telnet_port,
                filter: self.telnet_port.is_none(),
                message: "",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.telnet_port,
                filter: defaults.telnet_port.is_none(),
                message: "",
            },
            // Otherwise use the built in default.
            GooseValue {
                value: Some(DEFAULT_TELNET_PORT),
                filter: self.no_telnet,
                message: "",
            },
        ]);

        // Configure `websocket_host` and `websocket_port`, with their built in defaults
        // when the WebSocket Controller is enabled.
        self.websocket_host = self.get_value(vec![
            // Use --websocket-host if set.
            GooseValue {
                value: self.websocket_host.clone(),
                filter: self.websocket_host.is_none(),
                message: "",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.websocket_host.clone(),
                filter: defaults.websocket_host.is_none(),
                message: "",
            },
            // Otherwise use the built in default.
            GooseValue {
                value: Some(DEFAULT_CONTROLLER_HOST.to_string()),
                filter: !self.websocket,
                message: "",
            },
        ]);
        self.websocket_port = self.get_value(vec![
            // Use --websocket-port if set.
            GooseValue {
                value: self.websocket_port,
                filter: self.websocket_port.is_none(),
                message: "",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.websocket_port,
                filter: defaults.websocket_port.is_none(),
                message: "",
            },
            // Otherwise use the built in default.
            GooseValue {
                value: Some(DEFAULT_WEBSOCKET_PORT),
                filter: !self.websocket,
                message: "",
            },
        ]);

        // Configure `mcp`, `mcp_read_only`, `mcp_set_host`, `mcp_host`, `mcp_port` and
        // `mcp_token`, with the built in host and port when the MCP Controller is enabled.
        self.mcp = self
            .get_value(vec![
                // Use --mcp if set.
                GooseValue {
                    value: Some(self.mcp),
                    filter: !self.mcp,
                    message: "mcp",
                },
                // Use default if --mcp hasn't been set.
                GooseValue {
                    value: defaults.mcp,
                    filter: defaults.mcp.is_none(),
                    message: "",
                },
            ])
            .unwrap_or(false);
        self.mcp_read_only = self
            .get_value(vec![
                // Use --mcp-read-only if set.
                GooseValue {
                    value: Some(self.mcp_read_only),
                    filter: !self.mcp_read_only,
                    message: "mcp_read_only",
                },
                // Use default if --mcp-read-only hasn't been set.
                GooseValue {
                    value: defaults.mcp_read_only,
                    filter: defaults.mcp_read_only.is_none(),
                    message: "",
                },
            ])
            .unwrap_or(false);
        self.mcp_set_host = self
            .get_value(vec![
                // Use --mcp-set-host if set.
                GooseValue {
                    value: Some(self.mcp_set_host),
                    filter: !self.mcp_set_host,
                    message: "mcp_set_host",
                },
                // Use default if --mcp-set-host hasn't been set.
                GooseValue {
                    value: defaults.mcp_set_host,
                    filter: defaults.mcp_set_host.is_none(),
                    message: "",
                },
            ])
            .unwrap_or(false);
        self.mcp_host = self.get_value(vec![
            // Use --mcp-host if set.
            GooseValue {
                value: self.mcp_host.clone(),
                filter: self.mcp_host.is_none(),
                message: "",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.mcp_host.clone(),
                filter: defaults.mcp_host.is_none(),
                message: "",
            },
            // Otherwise use the built in default.
            GooseValue {
                value: Some(DEFAULT_CONTROLLER_HOST.to_string()),
                filter: !self.mcp,
                message: "",
            },
        ]);
        self.mcp_port = self.get_value(vec![
            // Use --mcp-port if set.
            GooseValue {
                value: self.mcp_port,
                filter: self.mcp_port.is_none(),
                message: "",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.mcp_port,
                filter: defaults.mcp_port.is_none(),
                message: "",
            },
            // Otherwise use the built in default.
            GooseValue {
                value: Some(DEFAULT_MCP_PORT),
                filter: !self.mcp,
                message: "",
            },
        ]);
        // The environment is read only for an MCP Controller that is on.
        let mcp_token_env = if self.mcp { env(MCP_TOKEN_ENV) } else { None };
        self.mcp_token = chosen_mcp_token(
            self.mcp_token.take(),
            mcp_token_env,
            defaults.mcp_token.clone(),
        );

        // Configure `dashboard`.
        self.dashboard = self
            .get_value(vec![
                // Use --dashboard if set.
                GooseValue {
                    value: Some(self.dashboard),
                    filter: !self.dashboard,
                    message: "dashboard",
                },
                // Use GooseDefault if not already set.
                GooseValue {
                    value: defaults.dashboard,
                    filter: defaults.dashboard.is_none(),
                    message: "dashboard",
                },
            ])
            .unwrap_or(false);

        // Configure `dashboard_control`.
        self.dashboard_control = self
            .get_value(vec![
                // Use --dashboard-control if set.
                GooseValue {
                    value: Some(self.dashboard_control),
                    filter: !self.dashboard_control,
                    message: "dashboard_control",
                },
                // Use GooseDefault if not already set.
                GooseValue {
                    value: defaults.dashboard_control,
                    filter: defaults.dashboard_control.is_none(),
                    message: "dashboard_control",
                },
            ])
            .unwrap_or(false);

        // Configure `dashboard_no_auth`.
        self.dashboard_no_auth = self
            .get_value(vec![
                // Use --dashboard-no-auth if set.
                GooseValue {
                    value: Some(self.dashboard_no_auth),
                    filter: !self.dashboard_no_auth,
                    message: "dashboard_no_auth",
                },
                // Use GooseDefault if not already set.
                GooseValue {
                    value: defaults.dashboard_no_auth,
                    filter: defaults.dashboard_no_auth.is_none(),
                    message: "dashboard_no_auth",
                },
            ])
            .unwrap_or(false);

        // Configure `dashboard_host`, with its built in default when the dashboard is
        // enabled.
        self.dashboard_host = self.get_value(vec![
            // Use --dashboard-host if set.
            GooseValue {
                value: self.dashboard_host.clone(),
                filter: self.dashboard_host.is_none(),
                message: "dashboard_host",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.dashboard_host.clone(),
                filter: defaults.dashboard_host.is_none(),
                message: "dashboard_host",
            },
            // Otherwise use the built in default.
            GooseValue {
                value: Some(DEFAULT_DASHBOARD_HOST.to_string()),
                filter: !self.dashboard,
                message: "",
            },
        ]);

        // Configure `dashboard_port`, with its built in default when the dashboard is
        // enabled. 0 picks a free port.
        self.dashboard_port = self.get_value(vec![
            // Use --dashboard-port if set.
            GooseValue {
                value: self.dashboard_port,
                filter: self.dashboard_port.is_none(),
                message: "dashboard_port",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.dashboard_port,
                filter: defaults.dashboard_port.is_none(),
                message: "dashboard_port",
            },
            // Otherwise use the built in default.
            GooseValue {
                value: Some(DEFAULT_DASHBOARD_PORT),
                filter: !self.dashboard,
                message: "",
            },
        ]);

        // Configure `dashboard_auth_token`.
        // Empty `message` intentionally: never log the raw auth token (shared secret).
        self.dashboard_auth_token = self.get_value(vec![
            // Use --dashboard-auth-token if set.
            GooseValue {
                value: self.dashboard_auth_token.clone(),
                filter: self.dashboard_auth_token.is_none(),
                message: "",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.dashboard_auth_token.clone(),
                filter: defaults.dashboard_auth_token.is_none(),
                message: "",
            },
        ]);

        // Configure `dashboard_max_clients`, with its built in default when the
        // dashboard is enabled.
        self.dashboard_max_clients = self.get_value(vec![
            // Use --dashboard-max-clients if set.
            GooseValue {
                value: self.dashboard_max_clients,
                filter: self.dashboard_max_clients.is_none(),
                message: "dashboard_max_clients",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.dashboard_max_clients,
                filter: defaults.dashboard_max_clients.is_none(),
                message: "dashboard_max_clients",
            },
            // Otherwise use the built in default.
            GooseValue {
                value: Some(DEFAULT_DASHBOARD_MAX_CLIENTS),
                filter: !self.dashboard,
                message: "",
            },
        ]);

        // Configure `no_percentiles_over_time`.
        self.no_percentiles_over_time = self
            .get_value(vec![
                // Use --no-percentiles-over-time if set.
                GooseValue {
                    value: Some(self.no_percentiles_over_time),
                    filter: !self.no_percentiles_over_time,
                    message: "no_percentiles_over_time",
                },
                // Otherwise use GooseDefault if set, with or without the
                // dashboard: it turns off the report's heatmap too.
                GooseValue {
                    value: defaults.no_percentiles_over_time,
                    filter: defaults.no_percentiles_over_time.is_none(),
                    message: "no_percentiles_over_time",
                },
            ])
            .unwrap_or(false);

        // Configure `no_autostart`.
        self.no_autostart = self
            .get_value(vec![
                // Use --no-autostart if set.
                GooseValue {
                    value: Some(self.no_autostart),
                    filter: !self.no_autostart,
                    message: "no_autostart",
                },
                // Use GooseDefault if not already set.
                GooseValue {
                    value: defaults.no_autostart,
                    filter: defaults.no_autostart.is_none(),
                    message: "no_autostart",
                },
            ])
            .unwrap_or(false);

        // Configure `no_gzip`.
        self.no_gzip = self
            .get_value(vec![
                // Use --no-gzip if set.
                GooseValue {
                    value: Some(self.no_gzip),
                    filter: !self.no_gzip,
                    message: "no_gzip",
                },
                // Use GooseDefault if not already set.
                GooseValue {
                    value: defaults.no_gzip,
                    filter: defaults.no_gzip.is_none(),
                    message: "no_gzip",
                },
            ])
            .unwrap_or(false);

        // Configure `accept_invalid_certs`
        self.accept_invalid_certs = self
            .get_value(vec![
                // Use --accept-invalid-certs if set.
                GooseValue {
                    value: Some(self.accept_invalid_certs),
                    filter: !self.accept_invalid_certs,
                    message: "accept_invalid_certs",
                },
                // Use GooseDefault if not already set.
                GooseValue {
                    value: defaults.accept_invalid_certs,
                    filter: defaults.accept_invalid_certs.is_none(),
                    message: "accept_invalid_certs",
                },
            ])
            .unwrap_or(false);

        // Configure `http1_only`
        self.http1_only = self
            .get_value(vec![
                // Use --http1-only if set.
                GooseValue {
                    value: Some(self.http1_only),
                    filter: !self.http1_only,
                    message: "http1_only",
                },
                // Use GooseDefault if not already set.
                GooseValue {
                    value: defaults.http1_only,
                    filter: defaults.http1_only.is_none(),
                    message: "http1_only",
                },
            ])
            .unwrap_or(false);

        self.co_mitigation = self.get_value(vec![
            // Use --co-mitigation if set.
            GooseValue {
                value: self.co_mitigation.clone(),
                filter: self.co_mitigation.is_none(),
                message: "co_mitigation",
            },
            // Otherwise use GooseDefault if set and not Worker.
            GooseValue {
                value: defaults.co_mitigation.clone(),
                filter: defaults.co_mitigation.is_none(),
                message: "co_mitigation",
            },
            // Otherwise default to GooseCoordinaatedOmissionMitigation::Disabled.
            GooseValue {
                value: Some(GooseCoordinatedOmissionMitigation::Disabled),
                filter: false,
                message: "",
            },
        ]);

        // Configure `throttle_requests`.
        self.throttle_requests = self.get_value(vec![
            // Use --throttle-requests if set.
            GooseValue {
                value: self.throttle_requests,
                filter: self.throttle_requests.is_none(),
                message: "throttle_requests",
            },
            // Otherwise use GooseDefault if set.
            GooseValue {
                value: defaults.throttle_requests,
                filter: defaults.throttle_requests.is_none(),
                message: "throttle_requests",
            },
        ]);

        // Configure `sticky_follow`.
        self.sticky_follow = self
            .get_value(vec![
                // Use --sticky-follow if set.
                GooseValue {
                    value: Some(self.sticky_follow),
                    filter: !self.sticky_follow,
                    message: "sticky_follow",
                },
                // Use GooseDefault if not already set.
                GooseValue {
                    value: defaults.sticky_follow,
                    filter: defaults.sticky_follow.is_none(),
                    message: "sticky_follow",
                },
            ])
            .unwrap_or(false);

        // Configure `drop_unread_bodies`.
        self.drop_unread_bodies = self
            .get_value(vec![
                // Use --drop-unread-bodies if set.
                GooseValue {
                    value: Some(self.drop_unread_bodies),
                    filter: !self.drop_unread_bodies,
                    message: "drop_unread_bodies",
                },
                // Use GooseDefault if not already set.
                GooseValue {
                    value: defaults.drop_unread_bodies,
                    filter: defaults.drop_unread_bodies.is_none(),
                    message: "drop_unread_bodies",
                },
            ])
            .unwrap_or(false);

        // Configure `threshold`: command line rules replace every default rule.
        self.threshold = if self.threshold.is_empty() {
            defaults.threshold.clone()
        } else {
            std::mem::take(&mut self.threshold)
        };
        if !self.threshold.is_empty() {
            info!("threshold = {:?}", self.threshold);
        }
        self.thresholds = self
            .threshold
            .iter()
            .map(|rule| rule.parse())
            .collect::<Result<_, _>>()?;

        // Configure `no_threshold_abort`.
        self.no_threshold_abort = self
            .get_value(vec![
                // Use --no-threshold-abort if set.
                GooseValue {
                    value: Some(self.no_threshold_abort),
                    filter: !self.no_threshold_abort,
                    message: "no_threshold_abort",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.no_threshold_abort,
                    filter: defaults.no_threshold_abort.is_none(),
                    message: "no_threshold_abort",
                },
            ])
            .unwrap_or(false);

        // Configure `threshold_abort_delay`.
        let threshold_abort_delay = self
            .threshold_abort_delay
            .as_deref()
            .map(|value| timespan("threshold_abort_delay", value))
            .transpose()?;
        self.threshold_abort_delay = self
            .get_value(vec![
                // Use --threshold-abort-delay if set.
                GooseValue {
                    value: threshold_abort_delay,
                    filter: threshold_abort_delay.is_none(),
                    message: "threshold_abort_delay",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.threshold_abort_delay,
                    filter: defaults.threshold_abort_delay.is_none(),
                    message: "threshold_abort_delay",
                },
            ])
            .map(|v| v.to_string());

        // Configure `pdf_scale` and `pdf_timeout` when PDF reports feature is enabled.
        #[cfg(feature = "pdf-reports")]
        {
            self.pdf_scale = self.get_value(vec![
                // Use --pdf-scale if set.
                GooseValue {
                    value: self.pdf_scale,
                    filter: self.pdf_scale.is_none(),
                    message: "pdf_scale",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.pdf_scale,
                    filter: defaults.pdf_scale.is_none(),
                    message: "pdf_scale",
                },
                // Otherwise use the built in default.
                GooseValue {
                    value: Some(DEFAULT_PDF_SCALE),
                    filter: false,
                    message: "",
                },
            ]);
            self.pdf_timeout = self.get_value(vec![
                // Use --pdf-timeout if set.
                GooseValue {
                    value: self.pdf_timeout,
                    filter: self.pdf_timeout.is_none(),
                    message: "pdf_timeout",
                },
                // Otherwise use GooseDefault if set.
                GooseValue {
                    value: defaults.pdf_timeout,
                    filter: defaults.pdf_timeout.is_none(),
                    message: "pdf_timeout",
                },
                // Otherwise use the built in default.
                GooseValue {
                    value: Some(DEFAULT_PDF_TIMEOUT),
                    filter: false,
                    message: "",
                },
            ]);
        }

        Ok(())
    }

    /// Whether the thresholds are checked while the run goes, so a failing one stops
    /// it: there is at least one, and `--no-threshold-abort` is not set.
    pub(crate) fn aborts_on_thresholds(&self) -> bool {
        !self.thresholds.is_empty() && !self.no_threshold_abort
    }

    /// What a test plan that never enters Maintain, holding its users steady, costs
    /// its thresholds: no rule can stop the run while it goes, when one could, as
    /// checking starts there, and no `rps` rule can pass, as `rps` counts only that
    /// time.
    pub(crate) fn threshold_plan_warning(&self) -> Option<String> {
        let aborts = self.aborts_on_thresholds();
        let rps = self
            .thresholds
            .iter()
            .any(crate::threshold::Threshold::is_rps);
        if !aborts && !rps {
            return None;
        }
        let plan = TestPlan::build(self).ok()?;
        if plan.steps.is_empty() || plan.holds() {
            return None;
        }
        let rps = if rps {
            "its rps rules can't pass, as they count only the time spent holding users steady"
        } else {
            ""
        };
        Some(if aborts {
            let rps = if rps.is_empty() {
                String::new()
            } else {
                format!(", and {rps}")
            };
            format!("the test plan never holds its users steady, which is when threshold checks start, so no threshold can stop this run while it goes; its rules are judged when it ends{rps}.")
        } else {
            format!("the test plan never holds its users steady, so {rps}.")
        })
    }

    /// The seconds to wait before the first threshold check, 0 when
    /// `--threshold-abort-delay` is not set.
    pub(crate) fn threshold_abort_delay_secs(&self) -> usize {
        seconds(&self.threshold_abort_delay)
    }

    /// The global host, `None` when no `--host` is set or it is empty.
    pub(crate) fn host(&self) -> Option<&str> {
        non_empty(&self.host)
    }

    /// The seconds to start all users in, 0 when `--increase-time` is not set.
    pub(crate) fn increase_time_secs(&self) -> usize {
        seconds(&self.increase_time)
    }

    /// The seconds to run once all users start, 0 when `--run-time` is not set.
    pub(crate) fn run_time_secs(&self) -> usize {
        seconds(&self.run_time)
    }

    /// The seconds to stop all users in, 0 when `--decrease-time` is not set.
    pub(crate) fn decrease_time_secs(&self) -> usize {
        seconds(&self.decrease_time)
    }

    /// The times each user runs its scenario, 0, no limit, when `--iterations` is not
    /// set.
    pub(crate) fn iterations(&self) -> usize {
        self.iterations.unwrap_or_default()
    }

    /// The scenario patterns `--scenarios` names, empty when every scenario runs.
    pub(crate) fn scenarios(&self) -> &[String] {
        self.scenarios
            .as_ref()
            .map_or(&[], |scenarios| scenarios.active.as_slice())
    }

    /// The most requests per second, 0, no cap, when `--throttle-requests` is not set.
    pub(crate) fn throttle_requests(&self) -> usize {
        self.throttle_requests.unwrap_or_default()
    }

    /// The Goose log file `--goose-log` names, or [`RUN_FOLDER`] when it is given
    /// without a path; `None` when it is not set or is empty.
    pub(crate) fn goose_log(&self) -> Option<&str> {
        non_empty(&self.goose_log)
    }

    /// The request log file `--request-log` names, or [`RUN_FOLDER`] when it is given
    /// without a path; `None` when it is not set or is empty.
    pub(crate) fn request_log(&self) -> Option<&str> {
        non_empty(&self.request_log)
    }

    /// The transaction log file `--transaction-log` names, or [`RUN_FOLDER`] when it is given
    /// without a path; `None` when it is not set or is empty.
    pub(crate) fn transaction_log(&self) -> Option<&str> {
        non_empty(&self.transaction_log)
    }

    /// The scenario log file `--scenario-log` names, or [`RUN_FOLDER`] when it is given
    /// without a path; `None` when it is not set or is empty.
    pub(crate) fn scenario_log(&self) -> Option<&str> {
        non_empty(&self.scenario_log)
    }

    /// The error log file `--error-log` names, or [`RUN_FOLDER`] when it is given
    /// without a path; `None` when it is not set or is empty.
    pub(crate) fn error_log(&self) -> Option<&str> {
        non_empty(&self.error_log)
    }

    /// The debug log file `--debug-log` names, or [`RUN_FOLDER`] when it is given
    /// without a path; `None` when it is not set or is empty.
    pub(crate) fn debug_log(&self) -> Option<&str> {
        non_empty(&self.debug_log)
    }

    /// The report files `--report-file` names, in the order given.
    pub(crate) fn report_paths(&self) -> Vec<String> {
        self.report_file
            .iter()
            .filter(|report| *report != RUN_FOLDER)
            .cloned()
            .collect()
    }

    /// The print ready HTML file, `None` when `--pdf-print-html` is not set or is empty.
    pub(crate) fn pdf_print_html(&self) -> Option<&str> {
        non_empty(&self.pdf_print_html)
    }

    /// The run's folder `--output-dir` names, `None` when it is not set or is empty.
    pub(crate) fn output_dir(&self) -> Option<&str> {
        non_empty(&self.output_dir)
    }

    /// The JSON report `--render-report` names, `None` when it is not set or is empty.
    pub(crate) fn render_report(&self) -> Option<&str> {
        non_empty(&self.render_report)
    }

    /// The notes `--notes` gives, `None` when it is not set or is empty.
    pub(crate) fn notes(&self) -> Option<&str> {
        non_empty(&self.notes)
    }

    /// Whether a log given without a path is gzipped, `kind` its index in
    /// the log names: with `--compress`, or as a Gaggle worker's manager
    /// names it.
    pub(crate) fn gzips_log(&self, kind: usize) -> bool {
        #[cfg(feature = "gaggle")]
        if let Some(gzip) = self.gaggle_log_gzip {
            return gzip.get(kind).copied().unwrap_or(false);
        }
        let _ = kind;
        self.compress.is_some()
    }

    /// The gzip level for every gzipped file: `--compress`, or 6.
    pub(crate) fn compression_level(&self) -> u32 {
        self.compress.unwrap_or(DEFAULT_COMPRESSION_LEVEL)
    }

    /// Whether a bare `--report-file` asks for report.json and report.html in the run's
    /// folder.
    pub(crate) fn report_in_folder(&self) -> bool {
        self.report_file.iter().any(|report| report == RUN_FOLDER)
    }

    /// Whether any log option was given without a path, to write into the run's folder.
    pub(crate) fn logs_in_folder(&self) -> bool {
        [
            &self.goose_log,
            &self.request_log,
            &self.transaction_log,
            &self.scenario_log,
            &self.error_log,
            &self.debug_log,
        ]
        .iter()
        .any(|log| log.as_deref() == Some(RUN_FOLDER))
    }

    /// Whether Save report starts on: with `--dashboard`, or a bare `--report-file`.
    /// Never with `--no-metrics`, which keeps no report.
    pub(crate) fn save_report_at_start(&self) -> bool {
        !self.no_metrics && (self.dashboard || self.report_in_folder())
    }

    /// Whether a run may need a folder: an output flag given without a path, or the
    /// dashboard, whose Save report can be turned on at any time.
    pub(crate) fn uses_run_folder(&self) -> bool {
        // A Gaggle manager keeps its workers' logs in its run's folder.
        #[cfg(feature = "gaggle")]
        if self.manager && self.data_logs() {
            return true;
        }
        self.report_in_folder() || self.logs_in_folder() || (self.dashboard && !self.no_metrics)
    }

    /// Each request, transaction, scenario, error and debug log and its
    /// format, in [`LOG_NAMES`](crate::runs::LOG_NAMES) order.
    pub(crate) fn logs_mut(
        &mut self,
    ) -> [(&mut Option<String>, &mut Option<GooseLogFormat>); crate::runs::LOG_NAMES.len()] {
        [
            (&mut self.request_log, &mut self.request_format),
            (&mut self.transaction_log, &mut self.transaction_format),
            (&mut self.scenario_log, &mut self.scenario_format),
            (&mut self.error_log, &mut self.error_format),
            (&mut self.debug_log, &mut self.debug_format),
        ]
    }

    /// [`Self::logs_mut`], to read.
    #[cfg(feature = "gaggle")]
    pub(crate) fn logs(
        &self,
    ) -> [(&Option<String>, &Option<GooseLogFormat>); crate::runs::LOG_NAMES.len()] {
        [
            (&self.request_log, &self.request_format),
            (&self.transaction_log, &self.transaction_format),
            (&self.scenario_log, &self.scenario_format),
            (&self.error_log, &self.error_format),
            (&self.debug_log, &self.debug_format),
        ]
    }

    /// Whether any request, transaction, scenario, error or debug log is set.
    #[cfg(feature = "gaggle")]
    pub(crate) fn data_logs(&self) -> bool {
        self.logs()
            .iter()
            .any(|(log, _)| log.as_deref().is_some_and(|log| !log.is_empty()))
    }

    /// This configuration as a Controller's `config` and `config-json` show it:
    /// an output flag given without a path reads `(the run's folder)`, not
    /// [`RUN_FOLDER`]. The dashboard auth token needs nothing here: its `Debug` and
    /// its JSON never hold it.
    pub(crate) fn shown(&self) -> GooseConfiguration {
        let mut shown = self.clone();
        for log in [
            &mut shown.goose_log,
            &mut shown.request_log,
            &mut shown.transaction_log,
            &mut shown.scenario_log,
            &mut shown.error_log,
            &mut shown.debug_log,
        ] {
            if let Some(path) = log.as_mut() {
                *path = shown_path(path);
            }
        }
        for report in &mut shown.report_file {
            *report = shown_path(report);
        }
        shown
    }

    /// Whether the graph data is kept for the whole run, with Save report set
    /// to `save_report`: true when a report will be written at the run's end,
    /// to a `--report-file` or `--pdf-print-html` path, or by Save report.
    pub(crate) fn keeps_full_graph(&self, save_report: bool) -> bool {
        !self.report_paths().is_empty() || self.pdf_print_html().is_some() || save_report
    }

    /// Whether only the dashboard asks for a run's folder: no output flag given
    /// without a path, and no `--output-dir`.
    pub(crate) fn folder_only_for_dashboard(&self) -> bool {
        !self.report_in_folder() && !self.logs_in_folder() && self.output_dir().is_none()
    }

    /// The address the dashboard listens on.
    pub(crate) fn dashboard_host(&self) -> &str {
        non_empty(&self.dashboard_host).unwrap_or(DEFAULT_DASHBOARD_HOST)
    }

    /// The port the dashboard listens on, 0 to pick a free port.
    #[cfg(feature = "dashboard")]
    pub(crate) fn dashboard_port(&self) -> u16 {
        self.dashboard_port.unwrap_or(DEFAULT_DASHBOARD_PORT)
    }

    /// The dashboard auth token, `None` when `--dashboard-auth-token` is not set or is
    /// empty.
    pub(crate) fn dashboard_auth_token(&self) -> Option<&str> {
        non_empty(&self.dashboard_auth_token)
    }

    /// The most dashboard pages that may follow the live stream at once.
    pub(crate) fn dashboard_max_clients(&self) -> usize {
        self.dashboard_max_clients
            .unwrap_or(DEFAULT_DASHBOARD_MAX_CLIENTS) as usize
    }

    /// The address the telnet Controller listens on.
    pub(crate) fn telnet_host(&self) -> &str {
        non_empty(&self.telnet_host).unwrap_or(DEFAULT_CONTROLLER_HOST)
    }

    /// The port the telnet Controller listens on.
    pub(crate) fn telnet_port(&self) -> u16 {
        self.telnet_port.unwrap_or(DEFAULT_TELNET_PORT)
    }

    /// The address the WebSocket Controller listens on.
    pub(crate) fn websocket_host(&self) -> &str {
        non_empty(&self.websocket_host).unwrap_or(DEFAULT_CONTROLLER_HOST)
    }

    /// The port the WebSocket Controller listens on.
    pub(crate) fn websocket_port(&self) -> u16 {
        self.websocket_port.unwrap_or(DEFAULT_WEBSOCKET_PORT)
    }

    /// The address the MCP Controller listens on.
    pub(crate) fn mcp_host(&self) -> &str {
        non_empty(&self.mcp_host).unwrap_or(DEFAULT_CONTROLLER_HOST)
    }

    /// The port the MCP Controller listens on.
    pub(crate) fn mcp_port(&self) -> u16 {
        self.mcp_port.unwrap_or(DEFAULT_MCP_PORT)
    }

    /// The MCP Controller's Bearer token, `None` when unset or empty.
    pub(crate) fn mcp_token(&self) -> Option<&str> {
        non_empty(&self.mcp_token)
    }

    /// How long a request may take: `--timeout`, or 60 seconds when it is not set.
    pub(crate) fn request_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(
            self.timeout
                .as_deref()
                .and_then(|timeout| timeout.parse().ok())
                .and_then(timeout_millis)
                .unwrap_or(DEFAULT_REQUEST_TIMEOUT_MS),
        )
    }

    /// The PDF scale factor, or the built in default before [`Self::configure`] runs.
    #[cfg(feature = "pdf-reports")]
    pub(crate) fn pdf_scale_or_default(&self) -> f64 {
        self.pdf_scale.unwrap_or(DEFAULT_PDF_SCALE)
    }

    /// The PDF generation timeout in seconds, or the built in default before
    /// [`Self::configure`] runs.
    #[cfg(feature = "pdf-reports")]
    pub(crate) fn pdf_timeout_or_default(&self) -> u64 {
        self.pdf_timeout.unwrap_or(DEFAULT_PDF_TIMEOUT)
    }

    /// Whether a report may be written: to a `--report-file` or
    /// `--pdf-print-html` path, or by the dashboard's Save report.
    pub(crate) fn writes_report(&self) -> bool {
        !self.report_file.is_empty() || self.pdf_print_html().is_some() || self.dashboard
    }

    /// Whether per second graph data is recorded: for a report
    /// ([`Self::writes_report`]), or the dashboard's charts.
    pub(crate) fn records_graph_data(&self) -> bool {
        #[cfg(feature = "gaggle")]
        if self.gaggle_records_graph {
            return true;
        }
        self.writes_report()
    }

    /// Whether response time histograms are kept for each second, for the
    /// dashboard's response time heatmap or the report's. Implies
    /// [`Self::records_graph_data`].
    pub(crate) fn records_latency_series(&self) -> bool {
        self.records_graph_data() && !self.no_percentiles_over_time && !self.no_metrics
    }

    /// Whether the per second histograms also fold into whole run columns,
    /// for the report's response time heatmap, the JSON report's
    /// percentiles over time and the dashboard's whole run view: whenever
    /// they are kept, as `GooseAttack::records_latency_columns` gives, for
    /// unit tests that build no GooseAttack.
    #[cfg(test)]
    pub(crate) fn records_latency_columns(&self) -> bool {
        self.records_latency_series()
    }

    /// Whether the heatmap also keeps coordinated omission mitigation's
    /// synthetic times: it tracks percentiles and mitigation is not disabled.
    pub(crate) fn records_synthetic_latency(&self) -> bool {
        self.records_latency_series()
            && self
                .co_mitigation
                .as_ref()
                .is_some_and(|m| m != &GooseCoordinatedOmissionMitigation::Disabled)
    }

    /// Validate configured [`GooseConfiguration`] values.
    pub(crate) fn validate(&self) -> Result<(), GooseError> {
        // Can't set both --verbose and --quiet.
        if self.verbose > 0 && self.quiet > 0 {
            return Err(GooseError::InvalidOption {
                option: "`configuration.verbose`".to_string(),
                value: self.verbose.to_string(),
                detail: "`configuration.verbose` can not be set with `configuration.quiet`."
                    .to_string(),
            });
        }

        // If set, increase rate must be non-zero, and at least one user a day.
        if let Some(increase_rate) = self.increase_rate.as_ref() {
            if increase_rate == "0" {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.increase_rate`".to_string(),
                    value: increase_rate.to_string(),
                    detail: "`configuration.increase_rate` must be non-zero.".to_string(),
                });
            }
            if increase_rate
                .parse::<f32>()
                .is_ok_and(util::below_one_user_a_day)
            {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.increase_rate`".to_string(),
                    value: increase_rate.to_string(),
                    detail: "`configuration.increase_rate` must be a number of at least 0.0000116 (one user a day).".to_string(),
                });
            }
        }

        // If set, decrease rate must be non-zero, and at least one user a day.
        if let Some(decrease_rate) = self.decrease_rate.as_ref() {
            if decrease_rate == "0" {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.decrease_rate`".to_string(),
                    value: decrease_rate.to_string(),
                    detail: "`configuration.decrease_rate` must be non-zero.".to_string(),
                });
            }
            if decrease_rate
                .parse::<f32>()
                .is_ok_and(util::below_one_user_a_day)
            {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.decrease_rate`".to_string(),
                    value: decrease_rate.to_string(),
                    detail: "`configuration.decrease_rate` must be a number of at least 0.0000116 (one user a day).".to_string(),
                });
            }
        }

        // If set, timeout must be a number that rounds to at least one millisecond.
        if let Some(timeout) = self.timeout.as_ref() {
            if !timeout_millis(number("timeout", timeout)?).is_some_and(|ms| ms >= 1) {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.timeout`".to_string(),
                    value: timeout.to_string(),
                    detail: "`configuration.timeout` must round to at least one millisecond: 0.0005 or more."
                        .to_string(),
                });
            }
        }

        // Validate `users`.
        if let Some(users) = self.users.as_ref() {
            if users == &0 {
                return Err(GooseError::InvalidOption {
                    option: "configuration.users".to_string(),
                    value: users.to_string(),
                    detail: "`configuration.users` must be set to at least 1.".to_string(),
                });
            }
        }

        // Validate `increase_time`.
        if self.increase_time_secs() > 0 {
            // Increase time can't be set with increase rate.
            if self.increase_rate.is_some() {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.increase_time`".to_string(),
                    value: self.increase_time_secs().to_string(),
                    detail: "`configuration.increase_time` can not be set with `configuration.increase_rate`.".to_string(),
                });
            }

            // Increase time requires at least 2 users.
            if let Some(users) = self.users.as_ref() {
                if users < &2 {
                    return Err(GooseError::InvalidOption {
                        option: "configuration.users".to_string(),
                        value: users.to_string(),
                        detail: "`configuration.users` must be set to at least 2 when `configuration.increase_time` is set.".to_string(),
                    });
                }
            }
        }

        // Validate `decrease_time`.
        if self.decrease_time_secs() > 0 {
            // Decrease time can't be set with decrease rate.
            if self.decrease_rate.is_some() {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.decrease_time`".to_string(),
                    value: self.decrease_time_secs().to_string(),
                    detail: "`configuration.decrease_time` can not be set with `configuration.decrease_rate`.".to_string(),
                });
            }

            // Decrease time requires at least 2 users.
            if let Some(users) = self.users.as_ref() {
                if users < &2 {
                    return Err(GooseError::InvalidOption {
                        option: "configuration.users".to_string(),
                        value: users.to_string(),
                        detail: "`configuration.users` must be set to at least 2 when `configuration.decrease_time` is set.".to_string(),
                    });
                }
            }
        }

        // Validate `test_plan`.
        if self.test_plan.is_some() {
            // The --users option isn't compatible with --test-plan.
            if let Some(users) = self.users.as_ref() {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.users`".to_string(),
                    value: users.to_string(),
                    detail: "`configuration.users` can not be set with `configuration.test_plan`."
                        .to_string(),
                });
            }
            // The --increase-time option isn't compatible with --test-plan.
            if self.increase_time_secs() > 0 {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.increase_time`".to_string(),
                    value: self.increase_time_secs().to_string(),
                    detail: "`configuration.increase_time` can not be set with `configuration.test_plan`.".to_string(),
                });
            }
            // The --increase-rate option isn't compatible with --test-plan.
            if let Some(increase_rate) = self.increase_rate.as_ref() {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.increase_rate`".to_string(),
                    value: increase_rate.to_string(),
                    detail:
                        "`configuration.increase_rate` can not be set with `configuration.test_plan`."
                            .to_string(),
                });
            }
            // The --decrease-time option isn't compatible with --test-plan.
            if self.decrease_time_secs() > 0 {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.decrease_time`".to_string(),
                    value: self.decrease_time_secs().to_string(),
                    detail: "`configuration.decrease_time` can not be set with `configuration.test_plan`.".to_string(),
                });
            }
            // The --decrease-rate option isn't compatible with --test-plan.
            if let Some(decrease_rate) = self.decrease_rate.as_ref() {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.decrease_rate`".to_string(),
                    value: decrease_rate.to_string(),
                    detail:
                        "`configuration.decrease_rate` can not be set with `configuration.test_plan`."
                            .to_string(),
                });
            }
            // The --run-time option isn't compatible with --test-plan.
            if self.run_time_secs() > 0 {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.run_time`".to_string(),
                    value: self.run_time_secs().to_string(),
                    detail:
                        "`configuration.run_time` can not be set with `configuration.test_plan`."
                            .to_string(),
                });
            }
            // The --no-reset-metrics option isn't compatible with --test-plan.
            if self.no_reset_metrics {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.no_reset_metrics`".to_string(),
                    value: self.no_reset_metrics.to_string(),
                    detail: "`configuration.no_reset_metrics` can not be set with `configuration.test_plan` (metrics are not reset)."
                        .to_string(),
                });
            }
        }

        // Validate `iterations`.
        if self.iterations() > 0 {
            // The --run-time option isn't compatible with --iterations.
            if self.run_time_secs() > 0 {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.run_time`".to_string(),
                    value: self.run_time_secs().to_string(),
                    detail:
                        "`configuration.run_time` can not be set with `configuration.iterations`."
                            .to_string(),
                });
            }
            // A ramp down starts once the ramp up ends and stops users whatever
            // iterations they have left, so neither --decrease-time nor
            // --decrease-rate is compatible with --iterations.
            if self.decrease_time_secs() > 0 {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.decrease_time`".to_string(),
                    value: self.decrease_time_secs().to_string(),
                    detail: "`configuration.decrease_time` can not be set with `configuration.iterations`.".to_string(),
                });
            }
            if let Some(decrease_rate) = self.decrease_rate.as_ref() {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.decrease_rate`".to_string(),
                    value: decrease_rate.to_string(),
                    detail: "`configuration.decrease_rate` can not be set with `configuration.iterations`.".to_string(),
                });
            }
            // The --test-plan option isn't compatible with --iterations.
            if self.test_plan.is_some() {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.iterations`".to_string(),
                    value: self.iterations().to_string(),
                    detail:
                        "`configuration.iterations` can not be set with `configuration.test_plan`."
                            .to_string(),
                });
            }
            // The --no-reset-metrics option isn't compatible with --iterations.
            if self.no_reset_metrics {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.no_reset_metrics`".to_string(),
                    value: self.no_reset_metrics.to_string(),
                    detail: "`configuration.no_reset_metrics` can not be set with `configuration.iterations` (metrics are not reset)."
                        .to_string(),
                });
            }
        }

        // Thresholds judge metrics, so need them.
        if self.no_metrics && !self.threshold.is_empty() {
            return Err(GooseError::InvalidOption {
                option: "`configuration.threshold`".to_string(),
                value: self.threshold.join(", "),
                detail: "`configuration.threshold` can not be set with `configuration.no_metrics`, as there would be no metrics to judge."
                    .to_string(),
            });
        }

        // A threshold abort delay delays a threshold's abort, so needs one that can abort.
        if let Some(delay) = self.threshold_abort_delay.as_ref() {
            if self.threshold.is_empty() {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.threshold_abort_delay`".to_string(),
                    value: delay.to_string(),
                    detail:
                        "`configuration.threshold_abort_delay` needs a `configuration.threshold`."
                            .to_string(),
                });
            }
            if self.no_threshold_abort {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.threshold_abort_delay`".to_string(),
                    value: delay.to_string(),
                    detail: "`configuration.threshold_abort_delay` can not be set with `configuration.no_threshold_abort`, which never stops the run."
                        .to_string(),
                });
            }
        }

        // An `rps` rule the throttle keeps the run from reaching can never pass.
        // A throttle of 0 is no throttle.
        if let Some(throttle) = self.throttle_requests.filter(|&throttle| throttle > 0) {
            for threshold in &self.thresholds {
                let Some((floor, inclusive)) = threshold.rate_floor() else {
                    continue;
                };
                let throttle = throttle as f64;
                if floor > throttle || (floor == throttle && !inclusive) {
                    let rule = threshold.to_string();
                    return Err(GooseError::InvalidOption {
                        option: "`configuration.threshold`".to_string(),
                        detail: format!(
                            "threshold {rule:?}: it can never pass; `configuration.throttle_requests` caps the run at {throttle} requests a second."
                        ),
                        value: rule,
                    });
                }
            }
        }

        if let Some(warning) = self.threshold_plan_warning() {
            warn!("{warning}");
        }

        // Validate `no_metrics`.
        if self.no_metrics {
            // Request log can't be written if metrics are disabled.
            if let Some(request_log) = self.request_log() {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.request_log`".to_string(),
                    value: shown_path(request_log),
                    detail: "`configuration.request_log` can not be set with `configuration.no_metrics`.".to_string(),
                });
            // Transaction log can't be written if metrics are disabled.
            } else if let Some(transaction_log) = self.transaction_log() {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.transaction_log`".to_string(),
                    value: shown_path(transaction_log),
                    detail:
                        "`configuration.transaction_log` can not be set with `configuration.no_metrics`."
                            .to_string(),
                });
            // Scenario log can't be written if metrics are disabled.
            } else if let Some(scenario_log) = self.scenario_log() {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.scenario_log`".to_string(),
                    value: shown_path(scenario_log),
                    detail:
                        "`configuration.scenario_log` can not be set with `configuration.no_metrics`."
                            .to_string(),
                });
            // Error log can't be written if metrics are disabled.
            } else if let Some(error_log) = self.error_log() {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.error_log`".to_string(),
                    value: shown_path(error_log),
                    detail:
                        "`configuration.error_log` can not be set with `configuration.no_metrics`."
                            .to_string(),
                });
            // Report file can't be written if metrics are disabled.
            } else if !self.report_file.is_empty() {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.report_file`".to_string(),
                    value: self
                        .report_file
                        .iter()
                        .map(|report| shown_path(report))
                        .collect::<Vec<_>>()
                        .join(", "),
                    detail:
                        "`configuration.report_file` can not be set with `configuration.no_metrics`."
                            .to_string(),
                });
            // Nor can the print ready HTML report.
            } else if let Some(pdf_print_html) = self.pdf_print_html() {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.pdf_print_html`".to_string(),
                    value: pdf_print_html.to_string(),
                    detail:
                        "`configuration.pdf_print_html` can not be set with `configuration.no_metrics`."
                            .to_string(),
                });
            // Coordinated Omission Mitigation can't be enabled if metrics are disabled.
            } else if self.co_mitigation.as_ref().unwrap()
                != &GooseCoordinatedOmissionMitigation::Disabled
            {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.co_mitigation`".to_string(),
                    value: format!("{:?}", self.co_mitigation.as_ref().unwrap()),
                    detail: "`configuration.co_mitigation` can not be set with `configuration.no_metrics`."
                        .to_string(),
                });
            }
        }

        // A report is written at the end of the run to a --report-file or
        // --pdf-print-html path, or by Save report, which a bare --report-file or
        // --dashboard turns on.
        let has_report = self.writes_report();
        if !has_report && self.no_granular_report {
            return Err(GooseError::InvalidOption {
                option: "`configuration.no_granular_report`".to_string(),
                value: true.to_string(),
                detail:
                    "`configuration.no_granular_report` (--no-granular-report) needs a report: add --report-file, --pdf-print-html or --dashboard."
                        .to_string(),
            });
        }

        // The gzip level, as GooseDefault::Compress can set any number.
        if let Some(level) = self.compress.filter(|level| !(1..=9).contains(level)) {
            return Err(GooseError::InvalidOption {
                option: "`configuration.compress`".to_string(),
                value: level.to_string(),
                detail: "`configuration.compress` (--compress) is a gzip level from 1 to 9."
                    .to_string(),
            });
        }

        // --output-dir sets the folder that output flags given without a path write to.
        // A Gaggle worker keeps it for the logs its manager may ask for.
        if let Some(output_dir) = self.output_dir() {
            if !self.uses_run_folder() && !self.is_worker() {
                let detail = if self.no_metrics {
                    "`configuration.output_dir` (--output-dir) would hold nothing: --dashboard and a bare --report-file write into it except under --no-metrics, which is given here, so give a bare --goose-log or --debug-log."
                } else {
                    "`configuration.output_dir` (--output-dir) would hold nothing: give an output flag without a path, such as a bare --report-file, or add --dashboard."
                };
                return Err(GooseError::InvalidOption {
                    option: "`configuration.output_dir`".to_string(),
                    value: output_dir.to_string(),
                    detail: detail.to_string(),
                });
            }
        }

        if self.keep_runs.is_some_and(|keep| keep > 0)
            && !self.save_report_at_start()
            && !self.is_worker()
        {
            return Err(GooseError::InvalidOption {
                option: "`configuration.keep_runs`".to_string(),
                value: self.keep_runs.unwrap().to_string(),
                detail: "`configuration.keep_runs` (--keep-runs) needs a saved run: add a bare --report-file or --dashboard, without --no-metrics."
                    .to_string(),
            });
        }

        // Graph data goes in a JSON report, which --pdf-print-html does not write.
        if self.report_graph_data && self.report_file.is_empty() && !self.dashboard {
            return Err(GooseError::InvalidOption {
                option: "`configuration.report_graph_data`".to_string(),
                value: true.to_string(),
                detail: "`configuration.report_graph_data` (--report-graph-data) needs a report: add --report-file or --dashboard."
                    .to_string(),
            });
        }

        // Notes are stored in the reports and shown in the dashboard.
        if let Some(notes) = self.notes() {
            if !has_report {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.notes`".to_string(),
                    value: notes.to_string(),
                    detail: "`configuration.notes` (--notes) would be stored nowhere: add --report-file, --pdf-print-html or --dashboard."
                        .to_string(),
                });
            }
        }

        // --render-report writes the JSON report it reads to the --report-file
        // paths, with that report's own notes and graph data.
        if let Some(render_report) = self.render_report() {
            if let Some(notes) = self.notes() {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.notes`".to_string(),
                    value: notes.to_string(),
                    detail: "`configuration.notes` (--notes) is not allowed with --render-report, which keeps the notes of the JSON report it reads."
                        .to_string(),
                });
            }
            if self.report_graph_data {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.report_graph_data`".to_string(),
                    value: true.to_string(),
                    detail: "`configuration.report_graph_data` (--report-graph-data) is not allowed with --render-report, which keeps the graph data of the JSON report it reads."
                        .to_string(),
                });
            }
            if self.report_paths().is_empty() {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.render_report`".to_string(),
                    value: render_report.to_string(),
                    detail: "`configuration.render_report` (--render-report) writes the reports --report-file names: add --report-file with a path, such as --report-file report.html."
                        .to_string(),
                });
            }
        }

        // The WebSocket Controller is on with --websocket and off without it, so
        // --no-websocket says nothing, and with --websocket contradicts it.
        if self.websocket && self.no_websocket {
            return Err(GooseError::InvalidOption {
                option: "`configuration.no_websocket`".to_string(),
                value: true.to_string(),
                detail: "`configuration.no_websocket` (--no-websocket) can't be used with `configuration.websocket` (--websocket): give one or the other".to_string(),
            });
        }
        if let Some(warning) = self.no_websocket_warning() {
            warn!("{warning}");
        }

        // Can't disable autostart unless a Controller or dashboard control can start the test.
        if self.no_autostart
            && self.no_telnet
            && !self.websocket
            && !self.mcp_controls()
            && !self.dashboard_control
        {
            return Err(GooseError::InvalidOption {
                option: "`configuration.no_autostart`".to_string(),
                value: true.to_string(),
                detail: "`configuration.no_autostart` (--no-autostart) requires a Controller or dashboard control to start the test: leave the telnet Controller on, or add `configuration.websocket` (--websocket), `configuration.mcp` (--mcp) without `configuration.mcp_read_only` (--mcp-read-only), or `configuration.dashboard_control` (--dashboard-control)"
                    .to_string(),
            });
        }

        /* @TODO:
        if let Some(co_mitigation) = self.co_mitigation.as_ref() {
            if co_mitigation != &GooseCoordinatedOmissionMitigation::Disabled
                && self.scheduler == GooseScheduler::Random
            {
                // Coordinated Omission Mitigation is not possible together with the random scheduler,
                // as it's impossible to calculate an accurate request cadence.
                return Err(GooseError::InvalidOption {
                    option: key.to_string(),
                    value: format!("{:?}", value),
                    detail: format!(
                        "{} can not be set together with GooseScheduler::Random.",
                        key
                    ),
                });
            }
        }
        */

        // A throttle of 0 means no throttle.
        if self.throttle_requests() > 0 {
            // Be sure throttle_requests is in allowed range.
            if self.throttle_requests() > crate::throttle::MAX_THROTTLE {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.throttle_requests`".to_string(),
                    value: self.throttle_requests().to_string(),
                    detail: "`configuration.throttle_requests` can not be set to more than 1,000,000 request per second.".to_string(),
                });
            }
        }

        // A Controller can't listen on a port the system picks, as the dashboard and
        // the Controllers' own log name the configured port.
        for (enabled, port, option) in [
            (!self.no_telnet, self.telnet_port(), "telnet_port"),
            (self.websocket, self.websocket_port(), "websocket_port"),
            (self.mcp, self.mcp_port(), "mcp_port"),
        ] {
            if enabled && port == 0 {
                return Err(GooseError::InvalidOption {
                    option: format!("`configuration.{option}`"),
                    value: port.to_string(),
                    detail: format!("`configuration.{option}` must be at least 1."),
                });
            }
        }

        // Validate baseline file exists and is parseable before running the load test.
        if let Some(ref baseline_file) = self.baseline_file {
            crate::metrics::load_baseline_file(baseline_file)?;
        }

        // Unified PDF configuration validation
        self.validate_pdf_configuration()?;

        // Dashboard bind host / auth token validation.
        self.validate_dashboard_config()?;
        self.validate_mcp_config()?;
        #[cfg(feature = "gaggle")]
        self.validate_gaggle()?;

        Ok(())
    }

    /// Validate dashboard configuration.
    ///
    /// When the dashboard is enabled and bound to a non-loopback address, an auth
    /// token is required. Loopback binds may omit the token (local trust model)
    /// unless control endpoints are enabled.
    ///
    /// `--dashboard-control` requires `--dashboard` (does not auto-enable) and a
    /// non-empty auth token even on loopback.
    ///
    /// `--dashboard-no-auth` lifts both token rules, needs `--dashboard`, and
    /// can't be given with a token.
    ///
    /// If `--dashboard` is set but the crate was built without the `dashboard`
    /// feature, returns a compile-time feature error.
    pub(crate) fn validate_dashboard_config(&self) -> Result<(), GooseError> {
        // Control requires --dashboard; do not auto-enable the observe dashboard.
        if self.dashboard_control && !self.dashboard {
            return Err(GooseError::InvalidOption {
                option: "`configuration.dashboard_control`".to_string(),
                value: "true".to_string(),
                detail: "`configuration.dashboard_control` (--dashboard-control) requires `configuration.dashboard` (--dashboard); control does not auto-enable the dashboard".to_string(),
            });
        }

        // No auth requires --dashboard too: alone it would serve nothing.
        if self.dashboard_no_auth && !self.dashboard {
            return Err(GooseError::InvalidOption {
                option: "`configuration.dashboard_no_auth`".to_string(),
                value: "true".to_string(),
                detail: "`configuration.dashboard_no_auth` (--dashboard-no-auth) requires `configuration.dashboard` (--dashboard); it does not enable the dashboard".to_string(),
            });
        }

        if !self.dashboard {
            return Ok(());
        }

        // Feature requires the HTTP server feature (DTO/builder always compile).
        // It is a default feature, so only a build that turned Goose's default
        // features off lacks it.
        if !cfg!(feature = "dashboard") {
            return Err(GooseError::FeatureNotEnabled {
                feature: "dashboard".to_string(),
                detail: "keep Goose's default features, \
                         or turn the feature on"
                    .to_string(),
            });
        }

        // At least one page must be able to follow the live stream.
        if self.dashboard_max_clients() == 0 {
            return Err(GooseError::InvalidOption {
                option: "`configuration.dashboard_max_clients`".to_string(),
                value: "0".to_string(),
                detail: "`configuration.dashboard_max_clients` must be at least 1.".to_string(),
            });
        }

        // A token and no token at once is a contradiction.
        if self.dashboard_no_auth && self.dashboard_auth_token().is_some() {
            return Err(GooseError::InvalidOption {
                option: "`configuration.dashboard_no_auth`".to_string(),
                value: "true".to_string(),
                detail: "`configuration.dashboard_no_auth` (--dashboard-no-auth) can't be used with `configuration.dashboard_auth_token` (--dashboard-auth-token): give one or the other".to_string(),
            });
        }

        // Without --dashboard-no-auth, control endpoints always require a
        // configured auth token, even on loopback.
        if self.dashboard_control
            && !self.dashboard_no_auth
            && self.dashboard_auth_token().is_none()
        {
            return Err(GooseError::InvalidOption {
                option: "`configuration.dashboard_control`".to_string(),
                value: "true".to_string(),
                detail: "`configuration.dashboard_control` (--dashboard-control) requires a non-empty `configuration.dashboard_auth_token` (--dashboard-auth-token), even on loopback, unless `configuration.dashboard_no_auth` (--dashboard-no-auth) is set".to_string(),
            });
        }

        let host = self.dashboard_host();
        if !is_loopback_bind(host)
            && !self.dashboard_no_auth
            && self.dashboard_auth_token().is_none()
        {
            return Err(GooseError::InvalidOption {
                option: "`configuration.dashboard_host`".to_string(),
                value: host.to_string(),
                detail: format!(
                    "`configuration.dashboard` is enabled with non-loopback host `{host}`; set `configuration.dashboard_auth_token` (--dashboard-auth-token) when binding outside loopback, or `configuration.dashboard_no_auth` (--dashboard-no-auth) to run without a token"
                ),
            });
        }

        Ok(())
    }

    /// Whether the MCP Controller can change the load test: on, and not read only.
    pub(crate) fn mcp_controls(&self) -> bool {
        self.mcp && !self.mcp_read_only
    }

    /// Validate the MCP Controller's configuration: `--mcp` needs a build with the
    /// `mcp` feature, as `--dashboard` needs the `dashboard` feature, and a host that
    /// is not loopback needs `--mcp-token`.
    pub(crate) fn validate_mcp_config(&self) -> Result<(), GooseError> {
        if !self.mcp {
            return Ok(());
        }
        if !cfg!(feature = "mcp") {
            return Err(GooseError::FeatureNotEnabled {
                feature: "mcp".to_string(),
                detail: "rebuild with `--features mcp`".to_string(),
            });
        }
        let host = self.mcp_host();
        if !is_loopback_bind(host) && self.mcp_token().is_none() {
            return Err(GooseError::InvalidOption {
                option: "`configuration.mcp_host`".to_string(),
                value: host.to_string(),
                detail: format!(
                    "`configuration.mcp` is enabled with non-loopback host `{host}`; set `configuration.mcp_token` (--mcp-token, or the {MCP_TOKEN_ENV} environment variable) when `configuration.mcp_host` (--mcp-host) is not a loopback address"
                ),
            });
        }
        Ok(())
    }

    /// The warning for `--no-websocket`, which Goose 0.18 command lines give and
    /// which now changes nothing.
    pub(crate) fn no_websocket_warning(&self) -> Option<&'static str> {
        self.no_websocket.then_some(
            "--no-websocket is no longer needed: the WebSocket Controller is off unless --websocket is given",
        )
    }

    /// Simplified PDF configuration validation.
    ///
    /// This ensures proper error handling when PDF functionality is requested but not available.
    /// Note: --pdf-print-html is always available as it only generates HTML+CSS without requiring Chromium.
    fn validate_pdf_configuration(&self) -> Result<(), GooseError> {
        let is_pdf = |path: &&String| {
            crate::runs::without_gz(&path.to_lowercase())
                .0
                .ends_with(".pdf")
        };
        let has_pdf_reports = self.report_file.iter().any(|path| is_pdf(&path));

        // Check if PDF report generation is requested but feature not compiled
        if !cfg!(feature = "pdf-reports") && has_pdf_reports {
            let pdf_file = self
                .report_file
                .iter()
                .find(is_pdf)
                .cloned()
                .unwrap_or_else(|| "*.pdf".to_string());

            return Err(GooseError::InvalidOption {
                option: "--report-file".to_string(),
                value: pdf_file,
                detail: "PDF reports require compiling with the 'pdf-reports' feature flag. Use: cargo build --features pdf-reports".to_string(),
            });
        }

        // Scale validation when feature is available
        #[cfg(feature = "pdf-reports")]
        if has_pdf_reports {
            let pdf_scale = self.pdf_scale_or_default();
            if !(0.1..=2.0).contains(&pdf_scale) {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.pdf_scale`".to_string(),
                    value: pdf_scale.to_string(),
                    detail: "`configuration.pdf_scale` must be between 0.1 and 2.0 (inclusive)."
                        .to_string(),
                });
            }
        }

        // PDF generation timeout validation when feature is available
        #[cfg(feature = "pdf-reports")]
        if has_pdf_reports {
            let pdf_timeout = self.pdf_timeout_or_default();
            if !(10..=600).contains(&pdf_timeout) {
                return Err(GooseError::InvalidOption {
                    option: "`configuration.pdf_timeout`".to_string(),
                    value: pdf_timeout.to_string(),
                    detail:
                        "`configuration.pdf_timeout` must be between 10 and 600 seconds (inclusive)."
                            .to_string(),
                });
            }
        }

        // A CHROME that can't run fails here, before anything is downloaded
        // or any user starts.
        #[cfg(feature = "pdf-reports")]
        if has_pdf_reports {
            if let Some(chrome) = crate::report::chrome::chrome_env() {
                crate::report::chrome::check_chrome_env(&chrome)
                    .map_err(crate::report::chrome::chrome_env_error)?;
            }
        }

        Ok(())
    }

    /// Optionally initialize the Goose logger which writes to standard out and/or to
    /// a configurable log file.
    pub(crate) fn initialize_goose_logger(&self) {
        // Configure debug output level.
        let debug_level = match self.verbose {
            0 => match self.quiet {
                0 => LevelFilter::Info,
                _ => LevelFilter::Warn,
            },
            1 => LevelFilter::Debug,
            _ => LevelFilter::Trace,
        };

        // Configure Goose log level.
        let log_level = match self.log_level {
            0 => LevelFilter::Warn,
            1 => LevelFilter::Info,
            2 => LevelFilter::Debug,
            _ => LevelFilter::Trace,
        };

        // Open the log file if configured, otherwise disable the log. A bare
        // --goose-log waits for the run's folder. The global logger is set once
        // for the process: a later `execute()` keeps writing the Goose log the
        // first one opened, and does not create the file again under it.
        if crate::logger::goose_log_installed() {
            debug!("the Goose log is already open");
        } else if let Some(goose_log) = self.goose_log() {
            let path = (goose_log != RUN_FOLDER).then(|| PathBuf::from(goose_log));
            let file = GooseLogFile::open(path.as_deref(), self.compression_level()).unwrap();
            match CombinedLogger::init(vec![
                SimpleLogger::new(debug_level, Config::default()),
                WriteLogger::new(log_level, Config::default(), file.clone()),
            ]) {
                Ok(_) => file.install(),
                Err(e) => {
                    info!("failed to initialize CombinedLogger: {e}");
                }
            }
            if let Some(path) = path {
                info!("Writing to log file: {}", path.display());
            }
        } else {
            match CombinedLogger::init(vec![SimpleLogger::new(debug_level, Config::default())]) {
                Ok(_) => (),
                Err(e) => {
                    info!("failed to initialize CombinedLogger: {e}");
                }
            }
        }

        info!("Output verbosity level: {debug_level}");
        info!("Logfile verbosity level: {log_level}");
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use std::time::Duration;

    /// Neither a configuration's JSON nor its `Debug`, plain or pretty, holds
    /// the dashboard auth token: a set token reads `(set)`, and no token
    /// still reads as none. A `GooseUser`, whose configuration is public, is
    /// no way around it.
    #[test]
    fn output_never_holds_the_dashboard_auth_token() {
        let token = "s3cret-token";
        let configuration =
            GooseConfiguration::parse_args_default(&["--dashboard-auth-token", token]).unwrap();
        let user = crate::goose::GooseUser::single(
            url::Url::parse("http://127.0.0.1/").unwrap(),
            &configuration,
        )
        .unwrap();
        for (path, text) in [
            ("json", serde_json::to_string(&configuration).unwrap()),
            ("debug", format!("{:?}", configuration)),
            ("pretty debug", format!("{:#?}", configuration)),
            (
                "shown json",
                serde_json::to_string(&configuration.shown()).unwrap(),
            ),
            ("shown debug", format!("{:#?}", configuration.shown())),
            ("user debug", format!("{:?}", user)),
        ] {
            assert!(!text.contains(token), "{}: {}", path, text);
            assert!(text.contains("(set)"), "{}: {}", path, text);
        }
        // The token Goose checks is still the real one.
        assert_eq!(configuration.dashboard_auth_token(), Some(token));
        assert_eq!(configuration.dashboard_auth_token.as_deref(), Some(token));

        let unset = GooseConfiguration::parse_args_default::<&str>(&[]).unwrap();
        assert_eq!(
            serde_json::to_value(&unset).unwrap()["dashboard_auth_token"],
            serde_json::Value::Null
        );
        assert!(format!("{:?}", unset).contains("dashboard_auth_token: None"));
    }

    /// The MCP Controller's token is hidden as the dashboard's is: no output holds
    /// it, from the command line or a default set in code.
    #[test]
    fn output_never_holds_the_mcp_token() {
        let token = "mcp-s3cret-token";
        let from_line =
            GooseConfiguration::parse_args_default(&["--mcp", "--mcp-token", token]).unwrap();
        let from_default = {
            let goose_attack = crate::GooseAttack::initialize_with_config(
                GooseConfiguration::parse_args_default(&["--mcp"]).unwrap(),
            )
            .unwrap()
            .set_default(GooseDefault::McpToken, token)
            .unwrap();
            assert_eq!(goose_attack.defaults.mcp_token.as_deref(), Some(token));
            let mut configuration = goose_attack.configuration.clone();
            configuration
                .configure_with_env(&goose_attack.defaults, no_env)
                .unwrap();
            configuration
        };
        // From GOOSE_MCP_TOKEN, given to configure without setting the
        // variable in this process.
        let from_env = {
            let mut configuration = GooseConfiguration::parse_args_default(&["--mcp"]).unwrap();
            configuration
                .configure_with_env(&GooseDefaults::default(), |name| {
                    (name == MCP_TOKEN_ENV).then(|| token.to_string())
                })
                .unwrap();
            configuration
        };
        for configuration in [from_line, from_default, from_env] {
            for (path, text) in [
                ("json", serde_json::to_string(&configuration).unwrap()),
                ("debug", format!("{:?}", configuration)),
                ("pretty debug", format!("{:#?}", configuration)),
                (
                    "shown json",
                    serde_json::to_string(&configuration.shown()).unwrap(),
                ),
                ("shown debug", format!("{:#?}", configuration.shown())),
            ] {
                assert!(!text.contains(token), "{}: {}", path, text);
                assert!(text.contains("(set)"), "{}: {}", path, text);
            }
            // The token Goose checks is still the real one.
            assert_eq!(configuration.mcp_token(), Some(token));
        }
    }

    /// An environment with no variables, for tests whose result a
    /// `GOOSE_MCP_TOKEN` exported where they run must not change.
    fn no_env(_name: &str) -> Option<String> {
        None
    }

    /// The token comes from `--mcp-token`, then `GOOSE_MCP_TOKEN`, then
    /// `GooseDefault::McpToken`; an empty variable counts as unset, and an
    /// empty flag still sets no token.
    #[test]
    fn mcp_token_precedence() {
        let some = |token: &str| Some(token.to_string());
        let cases = [
            ((None, None, None), None),
            ((some("flag"), None, None), some("flag")),
            ((None, some("env"), None), some("env")),
            ((None, None, some("default")), some("default")),
            ((some("flag"), some("env"), some("default")), some("flag")),
            ((None, some("env"), some("default")), some("env")),
            ((some("flag"), None, some("default")), some("flag")),
            ((some("flag"), some("env"), None), some("flag")),
            // An empty variable is as if it were unset.
            ((None, some(""), None), None),
            ((None, some(""), some("default")), some("default")),
            // An empty flag wins and sets no token, as before.
            ((some(""), some("env"), some("default")), some("")),
        ];
        for ((flag, env, default), expected) in cases {
            let case = format!("{:?} {:?} {:?}", flag, env, default);
            assert_eq!(chosen_mcp_token(flag, env, default), expected, "{}", case);
        }
        let mut empty_flag = GooseConfiguration::parse_args_default(&["--mcp"]).unwrap();
        empty_flag.mcp_token = chosen_mcp_token(some(""), some("env"), None);
        assert_eq!(empty_flag.mcp_token(), None);
    }

    /// `--mcp` without the feature fails as `--dashboard` does without its
    /// feature; with it, an address that is not loopback needs a token.
    #[test]
    fn mcp_validation() {
        let validate = |args: &[&str]| {
            let mut configuration = GooseConfiguration::parse_args_default(args).unwrap();
            configuration.configure_with_env(&GooseDefaults::default(), no_env)?;
            configuration.validate()
        };
        // Off by default, and the defaults it takes when on.
        let off = GooseConfiguration::parse_args_default::<&str>(&[]).unwrap();
        assert!(!off.mcp && !off.mcp_read_only && !off.mcp_set_host && off.mcp_token().is_none());
        assert_eq!((off.mcp_host(), off.mcp_port()), ("127.0.0.1", 5119));
        assert!(validate(&[]).is_ok());
        let on = validate(&["--mcp"]);
        if cfg!(feature = "mcp") {
            assert!(on.is_ok(), "{:?}", on);
            let detail = |error: GooseError| match error {
                GooseError::InvalidOption { option, detail, .. } => format!("{option}: {detail}"),
                other => panic!("expected an invalid option: {:?}", other),
            };
            let refused = detail(validate(&["--mcp", "--mcp-host", "0.0.0.0"]).unwrap_err());
            assert!(
                refused.starts_with("`configuration.mcp_host`"),
                "{}",
                refused
            );
            assert!(
                refused.contains("--mcp-token") && refused.contains("--mcp-host"),
                "{}",
                refused
            );
            assert!(refused.contains("GOOSE_MCP_TOKEN"), "{}", refused);
            assert!(validate(&["--mcp", "--mcp-host", "0.0.0.0", "--mcp-token", "t"]).is_ok());
            // A token from the environment is accepted as one from the flag.
            let mut from_env =
                GooseConfiguration::parse_args_default(&["--mcp", "--mcp-host", "0.0.0.0"])
                    .unwrap();
            from_env
                .configure_with_env(&GooseDefaults::default(), |_| Some("t".to_string()))
                .unwrap();
            assert_eq!(from_env.mcp_token(), Some("t"));
            assert!(from_env.validate().is_ok());
            // The variable is read only with --mcp.
            let mut off = GooseConfiguration::parse_args_default::<&str>(&[]).unwrap();
            off.configure_with_env(&GooseDefaults::default(), |_| Some("t".to_string()))
                .unwrap();
            assert_eq!(off.mcp_token, None);
            assert!(validate(&["--mcp", "--mcp-host", "::1"]).is_ok());
            // Port 0 is refused, as for telnet and WebSocket.
            let zero = detail(validate(&["--mcp", "--mcp-port", "0"]).unwrap_err());
            assert!(zero.starts_with("`configuration.mcp_port`"), "{}", zero);
            // A read only MCP Controller can not start the test.
            assert!(validate(&["--no-autostart", "--no-telnet", "--mcp"]).is_ok());
            assert!(matches!(
                validate(&["--no-autostart", "--no-telnet", "--mcp", "--mcp-read-only"]),
                Err(GooseError::InvalidOption { ref option, .. })
                    if option == "`configuration.no_autostart`"
            ));
        } else {
            match on {
                Err(GooseError::FeatureNotEnabled { feature, detail }) => {
                    assert_eq!(feature, "mcp");
                    assert_eq!(detail, "rebuild with `--features mcp`");
                }
                other => panic!("--mcp without the feature: {:?}", other),
            }
        }
    }

    #[test]
    fn set_defaults() {
        let host = "http://example.com/".to_string();
        let users: usize = 10;
        let run_time: usize = 10;
        let increase_rate = "2".to_string();
        let timeout = "45".to_string();
        let log_level: usize = 1;
        let goose_log = "custom-goose.log".to_string();
        let quiet: usize = 0;
        let verbose: usize = 0;
        let report_file = "custom-goose-report.html".to_string();
        let request_log = "custom-goose-request.log".to_string();
        let transaction_log = "custom-goose-transaction.log".to_string();
        let scenario_log = "custom-goose-scenario.log".to_string();
        let debug_log = "custom-goose-debug.log".to_string();
        let error_log = "custom-goose-error.log".to_string();
        let throttle_requests: usize = 25;

        // Not `initialize()`, which would parse the test harness's own arguments.
        let goose_attack = GooseAttack::initialize_with_config(GooseConfiguration::default())
            .unwrap()
            .set_default(GooseDefault::Host, host.as_str())
            .unwrap()
            .set_default(GooseDefault::Users, users)
            .unwrap()
            .set_default(GooseDefault::RunTime, run_time)
            .unwrap()
            .set_default(GooseDefault::IncreaseRate, increase_rate.as_str())
            .unwrap()
            .set_default(GooseDefault::LogLevel, log_level)
            .unwrap()
            .set_default(GooseDefault::GooseLog, goose_log.as_str())
            .unwrap()
            .set_default(GooseDefault::Quiet, quiet)
            .unwrap()
            .set_default(GooseDefault::Verbose, verbose)
            .unwrap()
            .set_default(GooseDefault::Timeout, timeout.as_str())
            .unwrap()
            .set_default(GooseDefault::RunningMetrics, 15)
            .unwrap()
            .set_default(GooseDefault::KeepRuns, 10)
            .unwrap()
            .set_default(GooseDefault::NoResetMetrics, true)
            .unwrap()
            .set_default(GooseDefault::NoMetrics, true)
            .unwrap()
            .set_default(GooseDefault::NoTransactionMetrics, true)
            .unwrap()
            .set_default(GooseDefault::NoScenarioMetrics, true)
            .unwrap()
            .set_default(GooseDefault::NoPrintMetrics, true)
            .unwrap()
            .set_default(GooseDefault::NoErrorSummary, true)
            .unwrap()
            .set_default(GooseDefault::NoTelnet, true)
            .unwrap()
            .set_default(GooseDefault::NoWebSocket, true)
            .unwrap()
            .set_default(GooseDefault::NoAutoStart, true)
            .unwrap()
            .set_default(GooseDefault::NoGzip, true)
            .unwrap()
            .set_default(GooseDefault::ReportFile, report_file.as_str())
            .unwrap()
            .set_default(GooseDefault::RequestLog, request_log.as_str())
            .unwrap()
            .set_default(GooseDefault::RequestFormat, GooseLogFormat::Raw)
            .unwrap()
            .set_default(GooseDefault::RequestBody, true)
            .unwrap()
            .set_default(GooseDefault::TransactionLog, transaction_log.as_str())
            .unwrap()
            .set_default(GooseDefault::TransactionFormat, GooseLogFormat::Raw)
            .unwrap()
            .set_default(GooseDefault::ScenarioLog, scenario_log.as_str())
            .unwrap()
            .set_default(GooseDefault::ScenarioFormat, GooseLogFormat::Raw)
            .unwrap()
            .set_default(GooseDefault::ErrorLog, error_log.as_str())
            .unwrap()
            .set_default(GooseDefault::ErrorFormat, GooseLogFormat::Csv)
            .unwrap()
            .set_default(GooseDefault::DebugLog, debug_log.as_str())
            .unwrap()
            .set_default(GooseDefault::DebugFormat, GooseLogFormat::Csv)
            .unwrap()
            .set_default(GooseDefault::NoDebugBody, true)
            .unwrap()
            .set_default(GooseDefault::NoStatusCodes, true)
            .unwrap()
            .set_default(
                GooseDefault::CoordinatedOmissionMitigation,
                GooseCoordinatedOmissionMitigation::Disabled,
            )
            .unwrap()
            .set_default(GooseDefault::ThrottleRequests, throttle_requests)
            .unwrap()
            .set_default(GooseDefault::StickyFollow, true)
            .unwrap()
            .set_default(GooseDefault::DropUnreadBodies, true)
            .unwrap()
            .set_default(GooseDefault::Dashboard, true)
            .unwrap()
            .set_default(GooseDefault::DashboardControl, true)
            .unwrap()
            .set_default(GooseDefault::DashboardHost, "127.0.0.1")
            .unwrap()
            .set_default(GooseDefault::DashboardPort, 5118)
            .unwrap()
            .set_default(GooseDefault::DashboardAuthToken, "secret")
            .unwrap()
            .set_default(GooseDefault::DashboardMaxClients, 64)
            .unwrap()
            .set_default(GooseDefault::Mcp, true)
            .unwrap()
            .set_default(GooseDefault::McpHost, "127.0.0.2")
            .unwrap()
            .set_default(GooseDefault::McpPort, 6119)
            .unwrap()
            .set_default(GooseDefault::McpReadOnly, true)
            .unwrap()
            .set_default(GooseDefault::McpSetHost, true)
            .unwrap();

        assert!(goose_attack.defaults.host == Some(host));
        assert!(goose_attack.defaults.users == Some(users));
        assert!(goose_attack.defaults.run_time == Some(run_time));
        assert!(goose_attack.defaults.increase_rate == Some(increase_rate));
        assert!(goose_attack.defaults.log_level == Some(log_level as u8));
        assert!(goose_attack.defaults.goose_log == Some(goose_log));
        assert!(goose_attack.defaults.request_body == Some(true));
        assert!(goose_attack.defaults.no_debug_body == Some(true));
        assert!(goose_attack.defaults.quiet == Some(quiet as u8));
        assert!(goose_attack.defaults.verbose == Some(verbose as u8));
        assert!(goose_attack.defaults.running_metrics == Some(15));
        assert!(goose_attack.defaults.keep_runs == Some(10));
        assert!(goose_attack.defaults.no_reset_metrics == Some(true));
        assert!(goose_attack.defaults.no_metrics == Some(true));
        assert!(goose_attack.defaults.no_transaction_metrics == Some(true));
        assert!(goose_attack.defaults.no_scenario_metrics == Some(true));
        assert!(goose_attack.defaults.no_print_metrics == Some(true));
        assert!(goose_attack.defaults.no_error_summary == Some(true));
        assert!(goose_attack.defaults.no_telnet == Some(true));
        assert!(goose_attack.defaults.no_websocket == Some(true));
        assert!(goose_attack.defaults.no_autostart == Some(true));
        assert!(goose_attack.defaults.timeout == Some(timeout));
        assert!(goose_attack.defaults.no_gzip == Some(true));
        assert!(goose_attack.defaults.report_file == Some(vec![report_file]));
        assert!(goose_attack.defaults.request_log == Some(request_log));
        assert!(goose_attack.defaults.request_format == Some(GooseLogFormat::Raw));
        assert!(goose_attack.defaults.error_log == Some(error_log));
        assert!(goose_attack.defaults.error_format == Some(GooseLogFormat::Csv));
        assert!(goose_attack.defaults.debug_log == Some(debug_log));
        assert!(goose_attack.defaults.debug_format == Some(GooseLogFormat::Csv));
        assert!(goose_attack.defaults.no_status_codes == Some(true));
        assert!(
            goose_attack.defaults.co_mitigation
                == Some(GooseCoordinatedOmissionMitigation::Disabled)
        );
        assert!(goose_attack.defaults.throttle_requests == Some(throttle_requests));
        assert!(goose_attack.defaults.sticky_follow == Some(true));
        assert!(goose_attack.defaults.drop_unread_bodies == Some(true));
        assert!(goose_attack.defaults.dashboard == Some(true));
        assert!(goose_attack.defaults.dashboard_control == Some(true));
        assert!(goose_attack.defaults.dashboard_host == Some("127.0.0.1".to_string()));
        assert!(goose_attack.defaults.dashboard_port == Some(5118));
        assert!(goose_attack.defaults.dashboard_auth_token == Some("secret".to_string()));
        assert!(goose_attack.defaults.mcp == Some(true));
        assert!(goose_attack.defaults.mcp_host == Some("127.0.0.2".to_string()));
        assert!(goose_attack.defaults.mcp_port == Some(6119));
        assert!(goose_attack.defaults.mcp_read_only == Some(true));
        assert!(goose_attack.defaults.mcp_set_host == Some(true));
        assert!(goose_attack.defaults.dashboard_max_clients == Some(64));
    }

    #[test]
    fn test_is_loopback_bind() {
        // IPv4 loopback (entire 127.0.0.0/8).
        assert!(is_loopback_bind("127.0.0.1"));
        assert!(is_loopback_bind("127.0.0.2"));
        assert!(is_loopback_bind(" 127.0.0.1 "));

        // IPv6 loopback, with and without brackets.
        assert!(is_loopback_bind("::1"));
        assert!(is_loopback_bind("[::1]"));

        // Special-cased hostname (no DNS).
        assert!(is_loopback_bind("localhost"));
        assert!(is_loopback_bind("LOCALHOST"));
        assert!(is_loopback_bind("LocalHost"));

        // Unspecified addresses are not loopback for auth policy.
        assert!(!is_loopback_bind("0.0.0.0"));
        assert!(!is_loopback_bind("::"));
        assert!(!is_loopback_bind("[::]"));

        // LAN / public / hostnames are not loopback.
        assert!(!is_loopback_bind("192.168.1.10"));
        assert!(!is_loopback_bind("loadgen.example.com"));
        assert!(!is_loopback_bind(""));
    }

    #[test]
    #[cfg(feature = "dashboard")]
    fn test_validate_dashboard_config() {
        // Disabled dashboard: always ok.
        let mut config = GooseConfiguration::default();
        assert!(config.validate_dashboard_config().is_ok());

        // Loopback without token: ok.
        config.dashboard = true;
        config.dashboard_host = Some("127.0.0.1".to_string());
        config.dashboard_auth_token = None;
        assert!(config.validate_dashboard_config().is_ok());

        config.dashboard_host = Some("localhost".to_string());
        assert!(config.validate_dashboard_config().is_ok());

        config.dashboard_host = Some("::1".to_string());
        assert!(config.validate_dashboard_config().is_ok());

        config.dashboard_host = Some("[::1]".to_string());
        assert!(config.validate_dashboard_config().is_ok());

        // Empty host treated as default loopback: ok without token.
        config.dashboard_host = None;
        assert!(config.validate_dashboard_config().is_ok());

        // Non-loopback without token: hard error.
        config.dashboard_host = Some("0.0.0.0".to_string());
        assert!(config.validate_dashboard_config().is_err());

        config.dashboard_host = Some("192.168.1.10".to_string());
        assert!(config.validate_dashboard_config().is_err());

        config.dashboard_host = Some("loadgen.example.com".to_string());
        assert!(config.validate_dashboard_config().is_err());

        // Non-loopback with token: ok.
        config.dashboard_auth_token = Some("s3cret".to_string());
        assert!(config.validate_dashboard_config().is_ok());

        // Token configured on loopback is also fine (enforced at runtime later).
        config.dashboard_host = Some("127.0.0.1".to_string());
        assert!(config.validate_dashboard_config().is_ok());

        // Control without --dashboard: hard error (does not auto-enable).
        let mut config = GooseConfiguration {
            dashboard: false,
            dashboard_control: true,
            dashboard_auth_token: Some("s3cret".to_string()),
            ..Default::default()
        };
        assert!(config.validate_dashboard_config().is_err());

        // Control with dashboard but empty token on loopback: hard error.
        config.dashboard = true;
        config.dashboard_host = Some("127.0.0.1".to_string());
        config.dashboard_auth_token = None;
        assert!(config.validate_dashboard_config().is_err());

        // Control with dashboard but empty token on localhost: hard error.
        config.dashboard_host = Some("localhost".to_string());
        assert!(config.validate_dashboard_config().is_err());

        // Control with dashboard and token on loopback: ok.
        config.dashboard_auth_token = Some("s3cret".to_string());
        assert!(config.validate_dashboard_config().is_ok());

        // Control with dashboard and token on non-loopback: ok.
        config.dashboard_host = Some("0.0.0.0".to_string());
        assert!(config.validate_dashboard_config().is_ok());
    }

    /// Every row of the dashboard matrix starts or is refused, a refusal
    /// naming the options at fault.
    #[test]
    #[cfg(feature = "dashboard")]
    fn dashboard_matrix_starts_or_names_the_refusal() {
        let mut failed = Vec::new();
        for row in DASHBOARD_ROWS {
            let result = GooseConfiguration::parse_args_default(row.args).and_then(|mut c| {
                c.configure(&GooseDefaults::default())?;
                c.validate_dashboard_config()
            });
            match (row.refusal, result) {
                (None, Ok(())) => {}
                (None, Err(e)) => failed.push(format!("{} must start: {e:?}", row.name)),
                (Some(_), Ok(())) => failed.push(format!("{} must be refused", row.name)),
                (Some(needles), Err(GooseError::InvalidOption { detail, .. })) => {
                    for needle in needles {
                        if !detail.contains(needle) {
                            failed.push(format!("{}: {needle:?} not in {detail:?}", row.name));
                        }
                    }
                }
                (Some(_), Err(e)) => failed.push(format!("{}: refused as {e:?}", row.name)),
            }
        }
        assert!(failed.is_empty(), "{:#?}", failed);
    }

    #[test]
    #[cfg(feature = "dashboard")]
    fn test_configure_dashboard_defaults() {
        // --dashboard only → host 127.0.0.1, port 5118, empty token, max clients 32.
        let mut config = GooseConfiguration {
            dashboard: true,
            ..Default::default()
        };
        config.configure(&GooseDefaults::default()).unwrap();
        assert!(config.dashboard);
        assert!(!config.dashboard_control);
        assert_eq!(config.dashboard_host.as_deref(), Some("127.0.0.1"));
        assert_eq!(config.dashboard_port, Some(5118));
        assert!(config.dashboard_auth_token.is_none());
        assert_eq!(config.dashboard_max_clients, Some(32));
        assert!(config.validate_dashboard_config().is_ok());

        // Dashboard disabled → host, port and max clients stay unset.
        let mut config = GooseConfiguration::default();
        config.configure(&GooseDefaults::default()).unwrap();
        assert!(!config.dashboard);
        assert!(!config.dashboard_control);
        assert!(config.dashboard_host.is_none());
        assert!(config.dashboard_port.is_none());
        assert!(config.dashboard_auth_token.is_none());
        assert!(config.dashboard_max_clients.is_none());

        // CLI host/port/max-clients override GooseDefault.
        let mut config = GooseConfiguration {
            dashboard: true,
            dashboard_host: Some("192.168.1.10".to_string()),
            dashboard_port: Some(9999),
            dashboard_auth_token: Some("cli-token".to_string()),
            dashboard_max_clients: Some(8),
            ..Default::default()
        };
        let defaults = GooseDefaults {
            dashboard_host: Some("10.0.0.1".to_string()),
            dashboard_port: Some(4000),
            dashboard_auth_token: Some("default-token".to_string()),
            dashboard_max_clients: Some(64),
            ..GooseDefaults::default()
        };
        config.configure(&defaults).unwrap();
        assert_eq!(config.dashboard_host.as_deref(), Some("192.168.1.10"));
        assert_eq!(config.dashboard_port, Some(9999));
        assert_eq!(config.dashboard_auth_token.as_deref(), Some("cli-token"));
        assert_eq!(config.dashboard_max_clients, Some(8));
        assert!(config.validate_dashboard_config().is_ok());

        // GooseDefault enablement without CLI flag; host/port from defaults.
        let mut config = GooseConfiguration::default();
        let defaults = GooseDefaults {
            dashboard: Some(true),
            dashboard_host: Some("0.0.0.0".to_string()),
            dashboard_port: Some(6000),
            ..GooseDefaults::default()
        };
        config.configure(&defaults).unwrap();
        assert!(config.dashboard);
        assert_eq!(config.dashboard_host.as_deref(), Some("0.0.0.0"));
        assert_eq!(config.dashboard_port, Some(6000));
        assert_eq!(config.dashboard_max_clients, Some(32));
        // Non-loopback without token fails validation after configure.
        assert!(config.validate_dashboard_config().is_err());

        // GooseDefault token fills when CLI token is empty.
        let mut config = GooseConfiguration {
            dashboard: true,
            dashboard_host: Some("0.0.0.0".to_string()),
            ..Default::default()
        };
        let defaults = GooseDefaults {
            dashboard_auth_token: Some("from-default".to_string()),
            dashboard_max_clients: Some(16),
            ..GooseDefaults::default()
        };
        config.configure(&defaults).unwrap();
        assert_eq!(config.dashboard_auth_token.as_deref(), Some("from-default"));
        assert_eq!(config.dashboard_max_clients, Some(16));
        assert!(config.validate_dashboard_config().is_ok());

        // GooseDefault enables dashboard_control when CLI flag is unset.
        let mut config = GooseConfiguration {
            dashboard: true,
            dashboard_auth_token: Some("token".to_string()),
            ..Default::default()
        };
        let defaults = GooseDefaults {
            dashboard_control: Some(true),
            ..GooseDefaults::default()
        };
        config.configure(&defaults).unwrap();
        assert!(config.dashboard_control);
        assert!(config.validate_dashboard_config().is_ok());

        // CLI --dashboard-control takes precedence over GooseDefault false.
        let mut config = GooseConfiguration {
            dashboard: true,
            dashboard_control: true,
            dashboard_auth_token: Some("token".to_string()),
            ..Default::default()
        };
        let defaults = GooseDefaults {
            dashboard_control: Some(false),
            ..GooseDefaults::default()
        };
        config.configure(&defaults).unwrap();
        assert!(config.dashboard_control);
        assert!(config.validate_dashboard_config().is_ok());
    }

    /// `GooseDefault::Compress` takes a gzip level, so any other type says
    /// it expected a usize.
    #[test]
    fn compress_default_expects_a_usize() {
        let attack = || GooseAttack::initialize_with_config(GooseConfiguration::default());
        #[allow(unused_mut)]
        let mut results = vec![
            attack().and_then(|a| a.set_default(GooseDefault::Compress, "6")),
            attack().and_then(|a| a.set_default(GooseDefault::Compress, true)),
            attack().and_then(|a| a.set_default(GooseDefault::Compress, GooseLogFormat::Json)),
            attack().and_then(|a| {
                a.set_default(
                    GooseDefault::Compress,
                    GooseCoordinatedOmissionMitigation::Disabled,
                )
            }),
        ];
        // GooseDefaultType<f64> exists only with the PDF reports.
        #[cfg(feature = "pdf-reports")]
        results.push(attack().and_then(|a| a.set_default(GooseDefault::Compress, 6.0)));
        for result in results {
            match result {
                Err(GooseError::InvalidOption { detail, .. }) => {
                    assert!(detail.contains("expected usize value"), "{}", detail)
                }
                _ => panic!("GooseDefault::Compress took a value that is not a usize"),
            }
        }
    }

    #[test]
    fn graph_data_helpers_truth_table() {
        // (no_metrics, report path, bare --report-file, dashboard) ->
        //     (records_graph_data, save_report_at_start)
        let cases = [
            ((false, false, false, false), (false, false)),
            ((false, false, false, true), (true, true)),
            ((false, true, false, false), (true, false)),
            ((false, false, true, false), (true, true)),
            ((false, true, true, true), (true, true)),
            // --no-metrics keeps no report, so Save report starts off.
            ((true, false, false, true), (true, false)),
        ];
        for ((no_metrics, path, bare, dashboard), expected) in cases {
            let mut report_file = Vec::new();
            if path {
                report_file.push("report.html".to_string());
            }
            if bare {
                report_file.push(RUN_FOLDER.to_string());
            }
            let configuration = GooseConfiguration {
                no_metrics,
                report_file,
                dashboard,
                ..Default::default()
            };
            assert_eq!(
                (
                    configuration.records_graph_data(),
                    configuration.save_report_at_start()
                ),
                expected,
                "no_metrics={no_metrics} path={path} bare={bare} dashboard={dashboard}"
            );
        }
    }

    /// A rendered report keeps the notes and graph data of the JSON report it
    /// is rendered from, so `--notes` and `--report-graph-data` are refused.
    #[test]
    fn render_report_refuses_notes_and_graph_data() {
        let render = || GooseConfiguration {
            render_report: Some("report.json".to_string()),
            report_file: vec!["report.html".to_string()],
            ..Default::default()
        };
        assert!(render().validate().is_ok());
        for (configuration, field) in [
            (
                GooseConfiguration {
                    notes: Some("new notes".to_string()),
                    ..render()
                },
                "`configuration.notes`",
            ),
            (
                GooseConfiguration {
                    report_graph_data: true,
                    ..render()
                },
                "`configuration.report_graph_data`",
            ),
        ] {
            match configuration.validate() {
                Err(GooseError::InvalidOption { option, detail, .. }) => {
                    assert_eq!(option, field);
                    assert!(detail.contains("--render-report"), "{}", detail);
                }
                other => panic!("{}: {:?}", field, other),
            }
        }
    }

    /// `GooseDefault::Notes` and `GooseDefault::ReportGraphData` set in code
    /// don't stop `--render-report`, which keeps the JSON report's own.
    #[test]
    fn render_report_ignores_notes_and_graph_data_defaults() {
        let mut configuration = GooseConfiguration {
            render_report: Some("report.json".to_string()),
            report_file: vec!["report.html".to_string()],
            ..Default::default()
        };
        let defaults = GooseDefaults {
            notes: Some("from code".to_string()),
            report_graph_data: Some(true),
            ..GooseDefaults::default()
        };
        configuration.configure(&defaults).unwrap();
        assert_eq!(configuration.notes(), None);
        assert!(!configuration.report_graph_data);
        assert!(configuration.validate().is_ok());
    }

    /// Only the dashboard asks for the folder when no output flag is given
    /// without a path and no `--output-dir`, from the command line or code.
    #[test]
    fn folder_only_for_dashboard_table() {
        let dashboard = || GooseConfiguration {
            dashboard: true,
            ..Default::default()
        };
        assert!(dashboard().folder_only_for_dashboard());
        for configuration in [
            GooseConfiguration {
                report_file: vec![RUN_FOLDER.to_string()],
                ..dashboard()
            },
            GooseConfiguration {
                request_log: Some(RUN_FOLDER.to_string()),
                ..dashboard()
            },
            GooseConfiguration {
                output_dir: Some("runs".to_string()),
                ..dashboard()
            },
        ] {
            assert!(!configuration.folder_only_for_dashboard());
        }
        let mut configuration = dashboard();
        let defaults = GooseDefaults {
            output_dir: Some("runs".to_string()),
            ..GooseDefaults::default()
        };
        configuration.configure(&defaults).unwrap();
        assert!(!configuration.folder_only_for_dashboard());
    }

    /// Under `--no-metrics` the dashboard saves nothing, so `--output-dir` with
    /// only `--dashboard` is refused, and the error never says to add
    /// `--dashboard`.
    #[test]
    fn output_dir_under_no_metrics_never_suggests_the_dashboard() {
        let configuration = GooseConfiguration {
            output_dir: Some("runs".to_string()),
            dashboard: true,
            no_metrics: true,
            co_mitigation: Some(GooseCoordinatedOmissionMitigation::Disabled),
            ..Default::default()
        };
        match configuration.validate() {
            Err(GooseError::InvalidOption { detail, .. }) => {
                assert!(detail.contains("except under --no-metrics"), "{}", detail);
                assert!(!detail.contains("add --dashboard"), "{}", detail);
            }
            other => panic!("{:?}", other),
        }
    }

    /// An empty `--render-report` is not given.
    #[test]
    fn an_empty_render_report_is_not_set() {
        let configuration = GooseConfiguration {
            render_report: Some(String::new()),
            notes: Some("kept".to_string()),
            report_file: vec!["report.html".to_string()],
            ..Default::default()
        };
        assert_eq!(configuration.render_report(), None);
        assert!(configuration.validate().is_ok());
    }

    #[test]
    fn no_granular_report_needs_a_report() {
        let mut configuration = GooseConfiguration {
            no_granular_report: true,
            ..Default::default()
        };
        assert!(configuration.validate().is_err());
        #[cfg(feature = "dashboard")]
        {
            configuration.dashboard = true;
            assert!(configuration.validate().is_ok());
            configuration.dashboard = false;
        }
        configuration.report_file = vec![RUN_FOLDER.to_string()];
        assert!(configuration.validate().is_ok());
        configuration.report_file = vec!["report.html".to_string()];
        assert!(configuration.validate().is_ok());
    }

    #[test]
    #[cfg(feature = "dashboard")]
    fn test_no_autostart_allows_dashboard_control() {
        // Helper: timespan fields must be "0" so validate() skips empty-string branches.
        let base = || GooseConfiguration {
            increase_time: Some("0".to_string()),
            decrease_time: Some("0".to_string()),
            run_time: Some("0".to_string()),
            no_autostart: true,
            no_telnet: true,
            no_websocket: true,
            ..Default::default()
        };

        // no_autostart with no Controllers and no dashboard-control: hard error.
        let config = base();
        assert!(config.validate().is_err());

        // no_autostart + dashboard-control (with dashboard + token): OK.
        let mut config = base();
        config.dashboard = true;
        config.dashboard_control = true;
        config.dashboard_auth_token = Some("s3cret".to_string());
        assert!(config.validate().is_ok());

        // no_autostart + telnet Controller still OK without dashboard-control.
        let mut config = base();
        config.no_telnet = false;
        assert!(config.validate().is_ok());
    }

    /// Without the `dashboard` feature, enabling `--dashboard` must fail validation.
    #[test]
    #[cfg(not(feature = "dashboard"))]
    fn test_dashboard_requires_feature() {
        let mut config = GooseConfiguration {
            dashboard: true,
            dashboard_host: Some("127.0.0.1".to_string()),
            ..Default::default()
        };
        match config.validate_dashboard_config() {
            Err(GooseError::FeatureNotEnabled { feature, detail }) => {
                assert_eq!(feature, "dashboard");
                assert_eq!(
                    detail,
                    "keep Goose's default features, \
                     or turn the feature on"
                );
            }
            other => panic!("--dashboard without the feature: {:?}", other),
        }
        // Control without feature also fails when dashboard is on.
        config.dashboard_control = true;
        config.dashboard_auth_token = Some("s3cret".to_string());
        assert!(config.validate_dashboard_config().is_err());
        // Disabled dashboard remains ok without the feature.
        config.dashboard = false;
        config.dashboard_control = false;
        assert!(config.validate_dashboard_config().is_ok());
    }

    #[test]
    fn no_percentiles_over_time_from_default() {
        let goose_attack = GooseAttack::initialize_with_config(GooseConfiguration::default())
            .unwrap()
            .set_default(GooseDefault::NoPercentilesOverTime, true)
            .unwrap();
        assert_eq!(goose_attack.defaults.no_percentiles_over_time, Some(true));
        let mut config = GooseConfiguration {
            dashboard: true,
            ..Default::default()
        };
        config.configure(&goose_attack.defaults).unwrap();
        assert!(config.no_percentiles_over_time);

        // Without the dashboard the default applies too, as does the flag
        // on the command line: both turn off the report's heatmap.
        let mut config = GooseConfiguration::default();
        config.configure(&goose_attack.defaults).unwrap();
        assert!(config.no_percentiles_over_time);
        assert!(config.validate().is_ok());
        assert!(!config.records_latency_series());
        assert!(!config.records_latency_columns());
        let mut config =
            GooseConfiguration::parse_args_default(&["--no-percentiles-over-time"]).unwrap();
        config.configure(&GooseDefaults::default()).unwrap();
        assert!(config.no_percentiles_over_time);
        assert!(config.validate().is_ok());
        assert!(!config.records_latency_series());
    }

    /// A test plan that overflows, or that has no users, is an error on the
    /// command line instead of a panic or a load test that never starts.
    #[test]
    fn test_plan_overflow_and_no_users_refused() {
        for plan in [
            "99999999999999999999,1s",
            "10,99999999999999999999h",
            "10,9999999999999999h",
            "10,18446744073709552",
            "18446744073709551615,1s;0,1s;1,1s",
            "0,1s",
            "١,1s",
            "10,١s",
            "0,1s;0,1h",
        ] {
            assert!(
                GooseConfiguration::parse_args_default(&["--test-plan", plan]).is_err(),
                "{}",
                plan
            );
        }
        // What was accepted is still accepted.
        for plan in ["10,1s;0,1s", "1,0", "100001,1h", "10, 1h2m3s ;0,30s"] {
            assert!(
                GooseConfiguration::parse_args_default(&["--test-plan", plan]).is_ok(),
                "{}",
                plan
            );
        }
    }

    /// `set_default(GooseDefault::TestPlan, ..)` returns an error for a plan
    /// it can't use instead of panicking.
    #[test]
    fn set_default_test_plan_refused() {
        for plan in ["foo", "99999999999999999999,1s", "0,1s"] {
            let result = GooseAttack::initialize_with_config(GooseConfiguration::default())
                .unwrap()
                .set_default(GooseDefault::TestPlan, plan);
            assert!(result.is_err(), "{}", plan);
        }
    }

    /// A time span too large on the command line, or as a default, stops the
    /// load test with an error before it starts instead of panicking.
    #[tokio::test]
    #[serial_test::serial]
    async fn time_span_overflow_refused() {
        use crate::goose::{Scenario, Transaction};

        async fn noop(_user: &mut crate::goose::GooseUser) -> crate::goose::TransactionResult {
            // Yield, so a load test that wrongly starts leaves the timer running.
            tokio::task::yield_now().await;
            Ok(())
        }
        // Two users, so the rule that increase and decrease times need at least
        // two users can not refuse a row in place of the overflow check.
        let base = [
            "--users",
            "2",
            "--no-telnet",
            "--no-websocket",
            "--quiet",
            "--host",
            "http://127.0.0.1",
        ];
        let scenario =
            || crate::scenario!("Overflow").register_transaction(crate::transaction!(noop));
        // Every row must be refused as too long, not by another rule. A value that
        // wraps instead of failing starts a load test that never ends, so each
        // row runs under a timeout and fails instead of hanging. Failures are
        // collected so the report names every failing row.
        let mut failures = Vec::new();
        let mut check = |row: String, option: &str, result| match result {
            Ok(Err(GooseError::InvalidOption { detail, .. }))
                if detail == format!("`configuration.{}` is too long.", option) => {}
            Ok(other) => failures.push(format!("{}: {:?}", row, other.map(|_| ()))),
            Err(_) => failures.push(format!("{}: started a load test", row)),
        };
        let timeout = std::time::Duration::from_secs(10);
        for (flag, option) in [
            ("--run-time", "run_time"),
            ("--increase-time", "increase_time"),
            ("--decrease-time", "decrease_time"),
        ] {
            for value in [
                "99999999999999999999h",
                "9999999999999999h",
                "18446744073709552",
                "5124095576030431h100s",
            ] {
                let mut args = base.to_vec();
                args.extend([flag, value]);
                let configuration = GooseConfiguration::parse_args_default(&args).unwrap();
                let attack = GooseAttack::initialize_with_config(configuration)
                    .unwrap()
                    .register_scenario(scenario());
                let result = tokio::time::timeout(timeout, attack.execute()).await;
                check(format!("{} {}", flag, value), option, result);
            }
        }
        for (option, key) in [
            ("run_time", GooseDefault::RunTime),
            ("increase_time", GooseDefault::IncreaseTime),
            ("decrease_time", GooseDefault::DecreaseTime),
        ] {
            let configuration = GooseConfiguration::parse_args_default(&base).unwrap();
            let attack = GooseAttack::initialize_with_config(configuration)
                .unwrap()
                .register_scenario(scenario())
                .set_default(key, usize::MAX)
                .unwrap();
            let result = tokio::time::timeout(timeout, attack.execute()).await;
            check(format!("default {}", option), option, result);
        }
        assert!(failures.is_empty(), "{:#?}", failures);
    }

    /// A command line rate slower than one user a day is refused, and one
    /// user a day is accepted.
    #[test]
    fn rate_below_one_user_a_day_refused() {
        for (flag, option) in [
            ("--increase-rate", "increase_rate"),
            ("--decrease-rate", "decrease_rate"),
        ] {
            // NaN and inf are refused as not numbers, in
            // option_that_is_not_a_number_is_refused.
            for (value, refused) in [
                ("0.0000001", true),
                ("0.00001157", true),
                ("0.0000116", false),
            ] {
                let mut config =
                    GooseConfiguration::parse_args_default(&["--users", "2", flag, value]).unwrap();
                config.configure(&GooseDefaults::default()).unwrap();
                match config.validate() {
                    Err(GooseError::InvalidOption { detail, .. }) if refused => assert_eq!(
                        detail,
                        format!(
                            "`configuration.{option}` must be a number of at least 0.0000116 (one user a day)."
                        )
                    ),
                    Ok(()) if !refused => {}
                    other => panic!("{} {}: {:?}", flag, value, other),
                }
            }
            // Zero keeps its own refusal.
            let mut config =
                GooseConfiguration::parse_args_default(&["--users", "2", flag, "0"]).unwrap();
            config.configure(&GooseDefaults::default()).unwrap();
            match config.validate() {
                Err(GooseError::InvalidOption { detail, .. }) => assert_eq!(
                    detail,
                    format!("`configuration.{}` must be non-zero.", option)
                ),
                other => panic!("{} 0: {:?}", flag, other),
            }
        }
    }

    /// A command line time span names why it is refused: a digit of another
    /// script before a unit, or a span too long.
    #[test]
    fn time_span_error_names_cause() {
        for (value, detail) in [
            (
                "\u{661}h",
                "`configuration.run_time` must use the ASCII digits 0 to 9.",
            ),
            (
                "99999999999999999999h",
                "`configuration.run_time` is too long.",
            ),
        ] {
            let mut config =
                GooseConfiguration::parse_args_default(&["--run-time", value]).unwrap();
            match config.configure(&GooseDefaults::default()) {
                Err(GooseError::InvalidOption { detail: got, .. }) => {
                    assert_eq!(got, detail, "{value}")
                }
                other => panic!("{}: {:?}", value, other),
            }
        }
    }

    /// A time span option, or a test plan step, that does not read as a time
    /// span all the way through is refused, not read as the part before it.
    #[test]
    fn time_span_with_trailing_text_is_refused() {
        for (flag, option) in [
            ("--run-time", "run_time"),
            ("--increase-time", "increase_time"),
            ("--decrease-time", "decrease_time"),
            ("--threshold-abort-delay", "threshold_abort_delay"),
        ] {
            for value in ["5 junk", "5s junk", "junk"] {
                let mut config = GooseConfiguration::parse_args_default(&[flag, value]).unwrap();
                match config.configure(&GooseDefaults::default()) {
                    Err(GooseError::InvalidOption { detail, .. }) => assert_eq!(
                        detail,
                        format!(
                            "`configuration.{}` must be whole seconds, or hours, minutes and seconds in that order, such as 90, 90s or 1h2m3s.",
                            option
                        ),
                        "{} {}",
                        flag,
                        value
                    ),
                    other => panic!("{} {}: {:?}", flag, value, other),
                }
            }
        }
        for step in ["10,5 junk", "10,5s junk", "10,junk"] {
            assert!(
                crate::test_plan::TestPlan::parse(step).is_err(),
                "{:?}",
                step
            );
        }
    }

    /// Serializes a configuration so two can be compared field by field.
    fn as_json(configuration: &GooseConfiguration) -> serde_json::Value {
        serde_json::to_value(configuration).unwrap()
    }

    /// A command line that uses every option at least once sets every field.
    #[test]
    fn command_line_sets_every_option() {
        let mut args = vec![
            "--version",
            "--list",
            "--host",
            "http://example.com/",
            "--users",
            "3",
            "--increase-rate",
            "2",
            "--increase-time",
            "5s",
            "--decrease-rate",
            "4",
            "--decrease-time",
            "6s",
            "--run-time",
            "7s",
            "--goose-log",
            "goose.log",
            "--log-level",
            "--log-level",
            "--quiet",
            "--verbose",
            "--verbose",
            "--verbose",
            "--running-metrics",
            "15",
            "--no-reset-metrics",
            "--no-metrics",
            "--no-transaction-metrics",
            "--no-scenario-metrics",
            "--no-print-metrics",
            "--no-error-summary",
            "--report-file",
            "a.html",
            "--report-file",
            "b.json",
            "--output-dir",
            "runs",
            "--keep-runs",
            "10",
            "--notes",
            "a note",
            "--report-graph-data",
            "--baseline-file",
            "baseline.json",
            "--no-granular-report",
            "--pdf-print-html",
            "print.html",
            "--request-log",
            "request.log",
            "--request-format",
            "json",
            "--request-body",
            "--transaction-log",
            "transaction.log",
            "--transaction-format",
            "csv",
            "--scenario-log",
            "scenario.log",
            "--scenario-format",
            "raw",
            "--error-log",
            "error.log",
            "--error-format",
            "pretty",
            "--debug-log",
            "debug.log",
            "--debug-format",
            "json",
            "--no-debug-body",
            "--no-status-codes",
            "--test-plan",
            "10,60s;0,30s",
            "--iterations",
            "8",
            "--scenarios",
            "one,two*",
            "--scenarios-list",
            "--no-telnet",
            "--telnet-host",
            "127.0.0.2",
            "--telnet-port",
            "6000",
            "--websocket",
            "--no-websocket",
            "--websocket-host",
            "127.0.0.3",
            "--websocket-port",
            "6001",
            "--dashboard",
            "--dashboard-control",
            "--dashboard-host",
            "127.0.0.4",
            "--dashboard-port",
            "6002",
            "--dashboard-auth-token",
            "token",
            "--dashboard-max-clients",
            "9",
            "--no-percentiles-over-time",
            "--no-autostart",
            "--no-gzip",
            "--timeout",
            "30",
            "--co-mitigation",
            "average",
            "--throttle-requests",
            "11",
            "--sticky-follow",
            "--drop-unread-bodies",
            "--accept-invalid-certs",
            "--http1-only",
        ];
        if cfg!(feature = "pdf-reports") {
            args.extend(["--pdf-scale", "1.5", "--pdf-timeout", "120"]);
        }

        let c = GooseConfiguration::parse_args_default(&args).unwrap();
        assert!(c.version);
        assert!(c.list);
        assert_eq!(c.host.as_deref(), Some("http://example.com/"));
        assert_eq!(c.users, Some(3));
        assert_eq!(c.increase_rate.as_deref(), Some("2"));
        assert_eq!(c.increase_time.as_deref(), Some("5s"));
        assert_eq!(c.decrease_rate.as_deref(), Some("4"));
        assert_eq!(c.decrease_time.as_deref(), Some("6s"));
        assert_eq!(c.run_time.as_deref(), Some("7s"));
        assert_eq!(c.goose_log.as_deref(), Some("goose.log"));
        assert_eq!(c.log_level, 2);
        assert_eq!(c.quiet, 1);
        assert_eq!(c.verbose, 3);
        assert_eq!(c.running_metrics, Some(15));
        assert!(c.no_reset_metrics);
        assert!(c.no_metrics);
        assert!(c.no_transaction_metrics);
        assert!(c.no_scenario_metrics);
        assert!(c.no_print_metrics);
        assert!(c.no_error_summary);
        assert_eq!(c.report_file, vec!["a.html", "b.json"]);
        assert_eq!(c.output_dir.as_deref(), Some("runs"));
        assert_eq!(c.keep_runs, Some(10));
        assert_eq!(c.notes.as_deref(), Some("a note"));
        assert!(c.report_graph_data);
        assert_eq!(c.baseline_file.as_deref(), Some("baseline.json"));
        assert!(c.no_granular_report);
        assert_eq!(c.pdf_print_html.as_deref(), Some("print.html"));
        #[cfg(feature = "pdf-reports")]
        {
            assert_eq!(c.pdf_scale, Some(1.5));
            assert_eq!(c.pdf_timeout, Some(120));
        }
        assert_eq!(c.request_log.as_deref(), Some("request.log"));
        assert_eq!(c.request_format, Some(GooseLogFormat::Json));
        assert!(c.request_body);
        assert_eq!(c.transaction_log.as_deref(), Some("transaction.log"));
        assert_eq!(c.transaction_format, Some(GooseLogFormat::Csv));
        assert_eq!(c.scenario_log.as_deref(), Some("scenario.log"));
        assert_eq!(c.scenario_format, Some(GooseLogFormat::Raw));
        assert_eq!(c.error_log.as_deref(), Some("error.log"));
        assert_eq!(c.error_format, Some(GooseLogFormat::Pretty));
        assert_eq!(c.debug_log.as_deref(), Some("debug.log"));
        assert_eq!(c.debug_format, Some(GooseLogFormat::Json));
        assert!(c.no_debug_body);
        assert!(c.no_status_codes);
        assert_eq!(
            c.test_plan.unwrap().steps,
            TestPlan::from_str("10,60s;0,30s").unwrap().steps
        );
        assert_eq!(c.iterations, Some(8));
        assert_eq!(
            c.scenarios.map(|scenarios| scenarios.active),
            Some(vec!["one".to_string(), "two*".to_string()])
        );
        assert!(c.scenarios_list);
        assert!(c.no_telnet);
        assert_eq!(c.telnet_host.as_deref(), Some("127.0.0.2"));
        assert_eq!(c.telnet_port, Some(6000));
        assert!(c.websocket);
        assert!(c.no_websocket);
        assert_eq!(c.websocket_host.as_deref(), Some("127.0.0.3"));
        assert_eq!(c.websocket_port, Some(6001));
        assert!(c.dashboard);
        assert!(c.dashboard_control);
        assert_eq!(c.dashboard_host.as_deref(), Some("127.0.0.4"));
        assert_eq!(c.dashboard_port, Some(6002));
        assert_eq!(c.dashboard_auth_token.as_deref(), Some("token"));
        assert_eq!(c.dashboard_max_clients, Some(9));
        assert!(c.no_percentiles_over_time);
        assert!(c.no_autostart);
        assert!(c.no_gzip);
        assert_eq!(c.timeout.as_deref(), Some("30"));
        assert_eq!(
            c.co_mitigation,
            Some(GooseCoordinatedOmissionMitigation::Average)
        );
        assert_eq!(c.throttle_requests, Some(11));
        assert!(c.sticky_follow);
        assert!(c.drop_unread_bodies);
        assert!(c.accept_invalid_certs);
        assert!(c.http1_only);
    }

    /// An option left off the command line keeps its `Default` value.
    #[test]
    fn absent_options_take_their_defaults() {
        let c = GooseConfiguration::parse_args_default::<&str>(&[]).unwrap();
        assert_eq!(as_json(&c), as_json(&GooseConfiguration::default()));
        assert!(c.scenarios.is_none());
    }

    /// Generates a test that a short option sets the same field as its long name,
    /// and that the field differs from its default.
    macro_rules! short_option_test {
        ($name:ident, $short:expr, $long:expr) => {
            #[test]
            fn $name() {
                let short = GooseConfiguration::parse_args_default(&$short).unwrap();
                let long = GooseConfiguration::parse_args_default(&$long).unwrap();
                let none = GooseConfiguration::parse_args_default::<&str>(&[]).unwrap();
                assert_eq!(as_json(&short), as_json(&long));
                assert_ne!(as_json(&short), as_json(&none));
            }
        };
    }

    short_option_test!(short_option_upper_v, ["-V"], ["--version"]);
    short_option_test!(short_option_l, ["-l"], ["--list"]);
    short_option_test!(
        short_option_upper_h,
        ["-H", "http://example.com/"],
        ["--host", "http://example.com/"]
    );
    short_option_test!(short_option_u, ["-u", "5"], ["--users", "5"]);
    short_option_test!(short_option_r, ["-r", "3"], ["--increase-rate", "3"]);
    short_option_test!(short_option_s, ["-s", "10s"], ["--increase-time", "10s"]);
    short_option_test!(short_option_t, ["-t", "1m"], ["--run-time", "1m"]);
    short_option_test!(
        short_option_upper_g,
        ["-G", "g.log"],
        ["--goose-log", "g.log"]
    );
    short_option_test!(short_option_g, ["-gg"], ["--log-level", "--log-level"]);
    short_option_test!(short_option_q, ["-qq"], ["--quiet", "--quiet"]);
    short_option_test!(short_option_v, ["-vvv"], ["-v", "--verbose", "-v"]);
    short_option_test!(
        short_option_upper_r,
        ["-R", "r.log"],
        ["--request-log", "r.log"]
    );
    short_option_test!(
        short_option_upper_t,
        ["-T", "t.log"],
        ["--transaction-log", "t.log"]
    );
    short_option_test!(
        short_option_upper_s,
        ["-S", "s.log"],
        ["--scenario-log", "s.log"]
    );
    short_option_test!(
        short_option_upper_e,
        ["-E", "e.log"],
        ["--error-log", "e.log"]
    );
    short_option_test!(
        short_option_upper_d,
        ["-D", "d.log"],
        ["--debug-log", "d.log"]
    );

    /// Short options combine, and take a value attached or after `=` on a long name.
    #[test]
    fn option_spellings() {
        let a =
            GooseConfiguration::parse_args_default(&["-lu7", "--host=http://h/", "-gv"]).unwrap();
        assert!(a.list);
        assert_eq!(a.users, Some(7));
        assert_eq!(a.host.as_deref(), Some("http://h/"));
        assert_eq!(a.log_level, 1);
        assert_eq!(a.verbose, 1);
    }

    /// A repeated option keeps its last value, a repeated flag stays set, and
    /// `--report-file` collects every value.
    #[test]
    fn repeated_options() {
        let c = GooseConfiguration::parse_args_default(&[
            "--users",
            "1",
            "-u",
            "2",
            "--host",
            "http://a/",
            "--host",
            "http://b/",
            "--no-gzip",
            "--no-gzip",
            "--report-file",
            "a.html",
            "--report-file",
            "a.html",
        ])
        .unwrap();
        assert_eq!(c.users, Some(2));
        assert_eq!(c.host.as_deref(), Some("http://b/"));
        assert!(c.no_gzip);
        assert_eq!(c.report_file, vec!["a.html", "a.html"]);
    }

    /// A value that begins with a hyphen goes after `=`. Given as its own argument it
    /// is read as an option, so `--host --users` is an error with a tip, never a host
    /// named `--users`, and `--goose-log --bogus` is a bare `--goose-log` and an
    /// unknown option, never a log file named `--bogus`.
    #[test]
    fn option_value_beginning_with_hyphen() {
        let c = GooseConfiguration::parse_args_default(&[
            "--goose-log=-g",
            "-H=--users",
            "--report-file=-r.html",
            "-R",
            "-",
        ])
        .unwrap();
        assert_eq!(c.goose_log.as_deref(), Some("-g"));
        assert_eq!(c.host.as_deref(), Some("--users"));
        assert_eq!(c.report_file, vec!["-r.html"]);
        assert_eq!(c.request_log.as_deref(), Some("-"));
        assert_eq!(c.log_level, 0);
        assert_eq!(c.users, None);

        for (args, tip_option) in [
            (&["--host", "--users"][..], "--host"),
            (&["-u", "-r"], "-u"),
            (&["--baseline-file", "-old.json"], "--baseline-file"),
            (&["--goose-log", "--bogus"], "--goose-log"),
            (
                &["--dashboard-auth-token", "-s3cret"],
                "--dashboard-auth-token",
            ),
        ] {
            match GooseConfiguration::parse_args_default(args) {
                Err(GooseError::InvalidOption {
                    option,
                    value,
                    detail,
                }) => {
                    let tip = format!(
                        "; tip: a value that begins with a hyphen goes after =, as in \
                         {tip_option}=<value>"
                    );
                    assert!(detail.ends_with(&tip), "{:?}: {}", args, detail);
                    // The value, which can be a token, is never echoed whole.
                    for field in [&option, &value, &detail] {
                        assert!(!field.contains("s3cret"), "{:?}: {}", args, field);
                    }
                }
                other => panic!("{:?}: {:?}", args, other),
            }
        }
        // A flag that takes no value gets no tip.
        match GooseConfiguration::parse_args_default(&["--no-gzip", "-x"]) {
            Err(GooseError::InvalidOption { detail, .. }) => {
                assert!(!detail.contains("tip"), "{}", detail)
            }
            other => panic!("{:?}", other),
        }
    }

    /// Each refusal says what is wrong: the type a default takes, the timeout
    /// rule the code applies, a negative number, the log formats, and the names
    /// of the options involved; and the help names what Goose is.
    #[test]
    fn messages_name_the_rule() {
        let detail = |result: Result<GooseConfiguration, GooseError>| match result {
            Err(GooseError::InvalidOption { option, detail, .. }) => (option, detail),
            other => panic!("{:?}", other),
        };

        // RunningMetrics takes a usize.
        match GooseAttack::initialize_with_config(GooseConfiguration::default())
            .unwrap()
            .set_default(GooseDefault::RunningMetrics, "x")
        {
            Err(GooseError::InvalidOption { detail, .. }) => assert_eq!(
                detail,
                "set_default(GooseDefault::RunningMetrics, x) expected usize value, received &str"
            ),
            Err(other) => panic!("{:?}", other),
            Ok(_) => panic!("RunningMetrics took a &str"),
        }

        // A timeout rounds to the millisecond, so 0.0005 is the least.
        assert!(validated(&["--timeout", "0.0005"], &Default::default()).is_ok());
        assert_eq!(
            detail(validated(&["--timeout", "0.0004"], &Default::default())).1,
            "`configuration.timeout` must round to at least one millisecond: 0.0005 or more."
        );

        // A negative number is not a value beginning with a hyphen.
        for args in [
            &["--users", "-1"][..],
            &["-u", "-1"],
            &["--iterations", "-2"],
        ] {
            let (_, detail) = detail(GooseConfiguration::parse_args_default(args));
            assert!(
                detail.ends_with(&format!("; tip: {} takes no negative number", args[0])),
                "{:?}: {}",
                args,
                detail
            );
            assert!(!detail.contains("goes after ="), "{:?}: {}", args, detail);
        }

        // An option that takes text takes a negative number as its value.
        let notes = GooseConfiguration::parse_args_default(&["--notes", "-20"]).unwrap();
        assert_eq!(notes.notes.as_deref(), Some("-20"));

        // Every log format the parser accepts is named.
        match "x".parse::<GooseLogFormat>() {
            Err(GooseError::InvalidOption { detail, .. }) => assert_eq!(
                detail,
                "Invalid log_format, expected: csv, json, raw, or pretty"
            ),
            other => panic!("{:?}", other),
        }

        // The options a refusal names are spelled as they are.
        let plan = ["--test-plan", "1,1s"];
        assert_eq!(
            detail(validated(
                &[&["--iterations", "1"][..], &plan].concat(),
                &Default::default()
            ))
            .1,
            "`configuration.iterations` can not be set with `configuration.test_plan`."
        );
        assert_eq!(
            detail(validated(
                &["--no-metrics", "--co-mitigation", "average"],
                &Default::default()
            ))
            .1,
            "`configuration.co_mitigation` can not be set with `configuration.no_metrics`."
        );
        for other in [&plan[..], &["--iterations", "1"]] {
            let (option, _) = detail(validated(
                &[&["--no-reset-metrics"][..], other].concat(),
                &Default::default(),
            ));
            assert_eq!(option, "`configuration.no_reset_metrics`");
        }

        // 0.19 has no distributed mode.
        assert!(help_for("--help", 80).starts_with(&format!("{}\n", HELP_ABOUT)));
    }

    /// `--report-file` and the six log options take an optional value: given without
    /// a path they write into the run's folder, by short and long name alike, and
    /// `""` still means no file.
    #[test]
    fn output_flags_take_an_optional_path() {
        let folder = "\0";
        for flags in [
            &["--report-file"][..],
            &["--goose-log"],
            &["-G"],
            &["--request-log"],
            &["-R"],
            &["--transaction-log"],
            &["-T"],
            &["--scenario-log"],
            &["-S"],
            &["--error-log"],
            &["-E"],
            &["--debug-log"],
            &["-D"],
        ] {
            let c = GooseConfiguration::parse_args_default(flags)
                .unwrap_or_else(|e| panic!("{:?}: {:?}", flags, e));
            let value = serde_json::to_value(&c).unwrap();
            let set: Vec<&str> = [
                "goose_log",
                "request_log",
                "transaction_log",
                "scenario_log",
                "error_log",
                "debug_log",
            ]
            .iter()
            .copied()
            .filter(|field| value[*field] == folder)
            .collect();
            if flags[0] == "--report-file" {
                assert_eq!(c.report_file, vec![folder]);
                assert!(set.is_empty());
            } else {
                assert_eq!(set.len(), 1, "{:?}", flags);
            }
        }

        // A bare option followed by another option leaves that option its own.
        let c = GooseConfiguration::parse_args_default(&["-G", "-g", "--request-log", "-u", "3"])
            .unwrap();
        assert_eq!(c.goose_log.as_deref(), Some(folder));
        assert_eq!(c.request_log.as_deref(), Some(folder));
        assert_eq!(c.log_level, 1);
        assert_eq!(c.users, Some(3));
        assert_eq!(c.goose_log(), Some(folder));
        assert_eq!(c.request_log(), Some(folder));

        // A bare --report-file twice is once; with paths, both are written.
        let c = GooseConfiguration::parse_args_default(&[
            "--report-file",
            "--report-file",
            "a.html",
            "--report-file",
        ])
        .unwrap();
        assert_eq!(c.report_paths(), vec!["a.html"]);
        assert!(c.report_file.contains(&folder.to_string()));

        // An empty path is still no file, as a GooseDefault can be turned off with.
        let c = GooseConfiguration::parse_args_default(&["--goose-log", "", "-R", ""]).unwrap();
        assert_eq!(c.goose_log.as_deref(), Some(""));
        assert_eq!(c.goose_log(), None);
        assert_eq!(c.request_log(), None);
    }

    /// A parse error names only what clap refused, never the rest of the command
    /// line, which can hold a `--dashboard-auth-token`.
    #[test]
    fn parse_error_never_copies_the_command_line() {
        for args in [
            &["--dashboard-auth-token", "s3cret", "-h"][..],
            &["--dashboard-auth-token", "s3cret", "extra"],
            &["--dashboard-auth-token", "s3cret", "--bogus"],
            &["--dashboard-auth-token", "s3cret", "--users", "many"],
        ] {
            match GooseConfiguration::parse_args_default(args) {
                Err(GooseError::InvalidOption {
                    option,
                    value,
                    detail,
                }) => {
                    for field in [&option, &value, &detail] {
                        assert!(!field.contains("s3cret"), "{:?}: {}", args, field);
                    }
                }
                other => panic!("{:?}: {:?}", args, other),
            }
        }
    }

    /// An invalid `GooseDefault::Scenarios` is an error naming the scenario, not a
    /// panic.
    #[test]
    fn set_default_invalid_scenarios_refused() {
        let result = GooseAttack::initialize_with_config(GooseConfiguration::default())
            .unwrap()
            .set_default(GooseDefault::Scenarios, "ok,a-b");
        match result {
            Err(GooseError::InvalidOption { option, value, .. }) => {
                assert_eq!(option, "`configuration.scenarios`");
                assert_eq!(value, "a-b");
            }
            other => panic!("{:?}", other.map(|_| ())),
        }
    }

    /// Unknown options, free arguments, missing values and bad values are errors
    /// that name the option, its value and clap's reason, without clap's usage.
    #[test]
    fn invalid_command_lines_are_errors() {
        for (args, expected_option, expected_value, expected_detail) in [
            (
                &["--bogus"][..],
                "--bogus",
                "--bogus",
                "unexpected argument '--bogus' found",
            ),
            (
                &["-u", "2", "extra"],
                "extra",
                "extra",
                "unexpected argument 'extra' found",
            ),
            (
                &["--users"],
                "--users <N>",
                "",
                "a value is required for '--users <N>' but none was supplied",
            ),
            (
                &["--users", "many"],
                "--users <N>",
                "many",
                "invalid value 'many' for '--users <N>': invalid digit found in string",
            ),
            (
                &["--no-gzip=true"],
                "--no-gzip",
                "true",
                "unexpected value 'true' for '--no-gzip' found; no more were expected",
            ),
            (
                &["--request-format", "xml"],
                "--request-format <FMT>",
                "xml",
                "invalid value 'xml' for '--request-format <FMT>'; possible values: json, csv, raw, pretty",
            ),
            (
                &["--co-mitigation", "sometimes"],
                "--co-mitigation <MODE>",
                "sometimes",
                "invalid value 'sometimes' for '--co-mitigation <MODE>'; possible values: average, maximum, minimum, disabled",
            ),
            (
                &["--telnet-port", "70000"],
                "--telnet-port <PORT>",
                "70000",
                "invalid value '70000' for '--telnet-port <PORT>': 70000 is not in 0..=65535",
            ),
            (
                &["--scenarios", "a-b"],
                "--scenarios <LIST>",
                "a-b",
                "invalid value 'a-b' for '--scenarios <LIST>': 'a-b' is not a scenario name: use letters, digits and _, with * as a wildcard; --scenarios-list prints the names.",
            ),
            (&["-h"], "-h", "", "help was requested"),
            (&["--help"], "--help", "", "help was requested"),
        ] {
            match GooseConfiguration::parse_args_default(args) {
                Err(GooseError::InvalidOption {
                    option,
                    value,
                    detail,
                }) => {
                    assert_eq!(option, expected_option, "{:?}", args);
                    assert_eq!(value, expected_value, "{:?}", args);
                    assert_eq!(detail, expected_detail, "{:?}", args);
                }
                other => panic!("{:?}: {:?}", args, other),
            }
        }
    }

    /// The format and mitigation options take their values, and the abbreviations
    /// of each, in any case.
    #[test]
    fn format_and_mitigation_values() {
        for (value, format) in [
            ("json", GooseLogFormat::Json),
            ("JSN", GooseLogFormat::Json),
            ("Csv", GooseLogFormat::Csv),
            ("raw", GooseLogFormat::Raw),
            ("PRETTY", GooseLogFormat::Pretty),
        ] {
            for option in [
                "--request-format",
                "--transaction-format",
                "--scenario-format",
                "--error-format",
                "--debug-format",
            ] {
                let c = GooseConfiguration::parse_args_default(&[option, value]).unwrap();
                let parsed = [
                    c.request_format,
                    c.transaction_format,
                    c.scenario_format,
                    c.error_format,
                    c.debug_format,
                ];
                assert_eq!(
                    parsed.iter().flatten().collect::<Vec<_>>(),
                    vec![&format],
                    "{option} {value}"
                );
            }
        }
        for (value, mitigation) in [
            ("average", GooseCoordinatedOmissionMitigation::Average),
            ("Avg", GooseCoordinatedOmissionMitigation::Average),
            ("mean", GooseCoordinatedOmissionMitigation::Average),
            ("MAX", GooseCoordinatedOmissionMitigation::Maximum),
            ("ma", GooseCoordinatedOmissionMitigation::Maximum),
            ("mini", GooseCoordinatedOmissionMitigation::Minimum),
            ("none", GooseCoordinatedOmissionMitigation::Disabled),
            ("No", GooseCoordinatedOmissionMitigation::Disabled),
            ("disable", GooseCoordinatedOmissionMitigation::Disabled),
        ] {
            let c = GooseConfiguration::parse_args_default(&["--co-mitigation", value]).unwrap();
            assert_eq!(c.co_mitigation, Some(mitigation), "{value}");
        }
    }

    /// The help width: the terminal's, else `COLUMNS`, else 80, at most 120.
    #[test]
    fn help_width_precedence() {
        assert_eq!(help_width_from(Some(100), Some("90".to_string())), 100);
        assert_eq!(help_width_from(None, Some("90".to_string())), 90);
        assert_eq!(help_width_from(None, Some(" 70 ".to_string())), 70);
        assert_eq!(help_width_from(None, None), 80);
        assert_eq!(help_width_from(None, Some("wide".to_string())), 80);
        assert_eq!(help_width_from(None, Some("0".to_string())), 80);
        assert_eq!(help_width_from(Some(300), None), 120);
        assert_eq!(help_width_from(None, Some("200".to_string())), 120);
    }

    /// `-h` or `--help` rendered as Goose prints it, for a load test named loadtest.
    fn help_for(flag: &str, width: usize) -> String {
        match command("loadtest", width).try_get_matches_from(["loadtest", flag]) {
            Err(e) if e.kind() == ErrorKind::DisplayHelp => tidy_help(&e.to_string()),
            other => panic!("{}: {:?}", flag, other),
        }
    }

    /// A version without its pre-release suffix or build metadata: the release a
    /// development build becomes.
    fn release_version(version: &str) -> &str {
        version.split(['-', '+']).next().unwrap_or(version)
    }

    #[test]
    fn release_version_drops_the_suffix() {
        assert_eq!(release_version("0.19.0-dev"), "0.19.0");
        assert_eq!(release_version("0.19.0"), "0.19.0");
        assert_eq!(release_version("1.0.0-rc.1"), "1.0.0");
        assert_eq!(release_version("1.0.0+build.5"), "1.0.0");
        assert_eq!(release_version("1.0.0-beta-2+build"), "1.0.0");
    }

    /// Help as the book shows it: the version on its first line is the release, so a
    /// development build's help reads as the release will print it.
    #[cfg(feature = "pdf-reports")]
    fn help_for_the_book(flag: &str) -> String {
        let help = help_for(flag, 80);
        let version = env!("CARGO_PKG_VERSION");
        let release = HELP_ABOUT.replacen(version, release_version(version), 1);
        let rest = help
            .strip_prefix(HELP_ABOUT)
            .unwrap_or_else(|| panic!("{} does not start with {:?}", flag, HELP_ABOUT));
        format!("{}{}", release, rest)
    }

    /// The book's runtime options page includes the `-h` and `--help` output from
    /// these files. They are rendered with every feature that adds an option,
    /// `pdf-reports` and `gaggle`, so they list every option, and CI's
    /// `--all-features` run checks them. Their first line names the release, not
    /// the development version, so a version bump fails this until they are
    /// regenerated.
    #[cfg(all(feature = "pdf-reports", feature = "gaggle"))]
    #[test]
    fn help_matches_the_book() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src/docs/goose-book/src/getting-started");
        let update = std::env::var_os("GOOSE_UPDATE_HELP").is_some();
        let mut stale = Vec::new();
        for (file, flag) in [
            ("runtime-options-short.txt", "-h"),
            ("runtime-options-long.txt", "--help"),
        ] {
            let help = help_for_the_book(flag);
            let path = dir.join(file);
            if update {
                std::fs::write(&path, &help).unwrap();
            } else if std::fs::read(&path).ok().as_deref() != Some(help.as_bytes()) {
                stale.push(path.display().to_string());
            }
        }
        assert!(
            stale.is_empty(),
            "the help no longer matches {}; regenerate with:\n  \
             GOOSE_UPDATE_HELP=1 cargo test --all-features --lib config::test::help_matches_the_book",
            stale.join(" and ")
        );
    }

    /// At 80 columns every line of `-h` and `--help` fits, and every option's
    /// summary is 40 characters or less and stays on its option's line.
    #[test]
    fn help_fits_80_columns() {
        let short = help_for("-h", 80);
        let long = help_for("--help", 80);
        for (flag, help) in [("-h", &short), ("--help", &long)] {
            for line in help.lines() {
                assert!(line.chars().count() <= 80, "{}: {:?}", flag, line);
            }
        }
        // A hidden option, such as `--no-websocket`, is in neither help.
        for arg in command("loadtest", 80)
            .get_arguments()
            .filter(|arg| !arg.is_hide_set())
        {
            let summary = arg
                .get_help()
                .expect("every option has a summary")
                .to_string();
            assert!(summary.chars().count() <= 40, "{:?}", summary);
            let flags = match (arg.get_short(), arg.get_long()) {
                (Some(short), Some(long)) => format!("-{short}, --{long}"),
                (None, Some(long)) => format!("--{long}"),
                (Some(short), None) => format!("-{short}"),
                (None, None) => panic!("{:?} has no flag", arg.get_id()),
            };
            let line = short
                .lines()
                .find(|line| {
                    line.trim_start()
                        .strip_prefix(&flags)
                        .is_some_and(|rest| rest.starts_with([' ', '.']))
                })
                .unwrap_or_else(|| panic!("no -h line for {}", flags));
            assert!(line.ends_with(&summary), "{:?}", line);
        }
    }

    /// A configuration built with `GooseConfiguration::default()`, as
    /// `GooseAttack::initialize_with_config` takes, gets the built in PDF scale
    /// and timeout, so a PDF report passes validation.
    #[cfg(feature = "pdf-reports")]
    #[test]
    fn default_configuration_gets_pdf_defaults() {
        let mut config = GooseConfiguration {
            report_file: vec!["report.pdf".to_string()],
            ..Default::default()
        };
        config.configure(&GooseDefaults::default()).unwrap();
        assert_eq!(as_json(&config)["pdf_scale"], 0.8);
        assert_eq!(as_json(&config)["pdf_timeout"], 60);
        if let Err(GooseError::InvalidOption { option, .. }) = config.validate_pdf_configuration() {
            assert!(!option.contains("pdf_scale"), "{}", option);
            assert!(!option.contains("pdf_timeout"), "{}", option);
        }
    }

    /// `--pdf-timeout 60` on the command line beats `GooseDefault::PdfTimeout`,
    /// although 60 is also the built in default.
    #[cfg(feature = "pdf-reports")]
    #[test]
    fn explicit_pdf_timeout_beats_goose_default() {
        let goose_attack = GooseAttack::initialize_with_config(GooseConfiguration::default())
            .unwrap()
            .set_default(GooseDefault::PdfTimeout, 120)
            .unwrap();
        let mut config = GooseConfiguration::parse_args_default(&["--pdf-timeout", "60"]).unwrap();
        config.configure(&goose_attack.defaults).unwrap();
        assert_eq!(as_json(&config)["pdf_timeout"], 60);

        // Without it on the command line, the GooseDefault wins.
        let mut config = GooseConfiguration::parse_args_default::<&str>(&[]).unwrap();
        config.configure(&goose_attack.defaults).unwrap();
        assert_eq!(as_json(&config)["pdf_timeout"], 120);
    }

    /// `--pdf-scale` beats `GooseDefault::PdfScale`, which beats the built in
    /// default, and `PdfScale` takes an `f64`.
    #[cfg(feature = "pdf-reports")]
    #[test]
    fn pdf_scale_precedence() {
        let goose_attack = GooseAttack::initialize_with_config(GooseConfiguration::default())
            .unwrap()
            .set_default(GooseDefault::PdfScale, 1.25)
            .unwrap();
        let mut config = GooseConfiguration::parse_args_default(&["--pdf-scale", "0.8"]).unwrap();
        config.configure(&goose_attack.defaults).unwrap();
        assert_eq!(config.pdf_scale, Some(0.8));

        let mut config = GooseConfiguration::default();
        config.configure(&goose_attack.defaults).unwrap();
        assert_eq!(config.pdf_scale, Some(1.25));

        let mut config = GooseConfiguration::default();
        config.configure(&GooseDefaults::default()).unwrap();
        assert_eq!(config.pdf_scale, Some(0.8));

        assert!(
            GooseAttack::initialize_with_config(GooseConfiguration::default())
                .unwrap()
                .set_default(GooseDefault::PdfScale, 1)
                .is_err()
        );
        assert!(
            GooseAttack::initialize_with_config(GooseConfiguration::default())
                .unwrap()
                .set_default(GooseDefault::PdfTimeout, 1.5)
                .is_err()
        );
    }

    /// `--no-debug-body` on its own leaves response bodies out of the debug log.
    #[test]
    fn no_debug_body_alone_is_kept() {
        let mut config = GooseConfiguration::parse_args_default(&["--no-debug-body"]).unwrap();
        config.configure(&GooseDefaults::default()).unwrap();
        assert!(config.no_debug_body);
    }

    /// `--no-granular-report` changes report graphs only, not the debug log.
    #[test]
    fn no_granular_report_keeps_debug_bodies() {
        let mut config = GooseConfiguration::parse_args_default(&["--no-granular-report"]).unwrap();
        config.configure(&GooseDefaults::default()).unwrap();
        assert!(config.no_granular_report);
        assert!(!config.no_debug_body);
    }

    /// `GooseDefault::NoGranularData` sets `no_granular_report`, and the command
    /// line still wins over it.
    #[test]
    fn no_granular_data_default_is_applied() {
        let goose_attack = GooseAttack::initialize_with_config(GooseConfiguration::default())
            .unwrap()
            .set_default(GooseDefault::NoGranularData, true)
            .unwrap();
        let mut config = GooseConfiguration::default();
        config.configure(&goose_attack.defaults).unwrap();
        assert!(config.no_granular_report);
        assert!(!config.no_debug_body);

        // The command line can only turn the flag on, so a default of false
        // shows the command line winning.
        let goose_attack = GooseAttack::initialize_with_config(GooseConfiguration::default())
            .unwrap()
            .set_default(GooseDefault::NoGranularData, false)
            .unwrap();
        let mut config = GooseConfiguration::parse_args_default(&["--no-granular-report"]).unwrap();
        config.configure(&goose_attack.defaults).unwrap();
        assert!(config.no_granular_report);
    }

    /// The request timeout `--timeout` gives the HTTP client, once configured.
    fn configured_timeout(timeout: &str) -> std::time::Duration {
        let mut config = GooseConfiguration::parse_args_default(&["--timeout", timeout]).unwrap();
        config.configure(&GooseDefaults::default()).unwrap();
        config.validate().unwrap();
        config.request_timeout()
    }

    /// A fractional `--timeout` is kept to the millisecond, not truncated to whole
    /// seconds.
    #[test]
    fn fractional_timeout_is_kept() {
        assert_eq!(configured_timeout("0.5"), Duration::from_millis(500));
        assert_eq!(configured_timeout("1.5"), Duration::from_millis(1_500));
        assert_eq!(configured_timeout("15"), Duration::from_secs(15));
        // An f32 kept seven digits and gave 20000.002 seconds.
        assert_eq!(
            configured_timeout("20000.001"),
            Duration::from_millis(20_000_001)
        );
        assert_eq!(
            GooseConfiguration::default().request_timeout(),
            Duration::from_secs(60)
        );
    }

    /// An option that takes a number and is given something else is an error that
    /// names it, not a warning and a default, on the command line and in code.
    #[test]
    fn option_that_is_not_a_number_is_refused() {
        for (flag, option) in [
            ("--timeout", "timeout"),
            ("--increase-rate", "increase_rate"),
            ("--decrease-rate", "decrease_rate"),
        ] {
            // NaN and infinity parse as floats, but are not numbers a rate or a
            // timeout can use; the Controllers refuse them too.
            for bad in ["abc", "NaN", "nan", "inf", "infinity"] {
                let mut config =
                    GooseConfiguration::parse_args_default(&["--users", "2", flag, bad]).unwrap();
                match config.configure(&GooseDefaults::default()) {
                    Err(GooseError::InvalidOption {
                        option: got,
                        value,
                        detail,
                    }) => {
                        assert_eq!(got, format!("`configuration.{option}`"));
                        assert_eq!(value, bad);
                        assert_eq!(
                            detail,
                            format!("`configuration.{option}` must be a number.")
                        );
                    }
                    other => panic!("{} {}: {:?}", flag, bad, other),
                }
            }
        }
        for key in [
            GooseDefault::Timeout,
            GooseDefault::IncreaseRate,
            GooseDefault::DecreaseRate,
        ] {
            let goose_attack = GooseAttack::initialize_with_config(GooseConfiguration::default())
                .unwrap()
                .set_default(key, "NaN")
                .unwrap();
            let mut config = GooseConfiguration::default();
            assert!(config.configure(&goose_attack.defaults).is_err());
        }
    }

    /// A timeout that rounds to less than one millisecond would fail every request,
    /// so it is refused.
    #[test]
    fn timeout_below_one_millisecond_refused() {
        for timeout in ["0.0001", "0.00049", "0", "-1"] {
            let mut config =
                GooseConfiguration::parse_args_default(&["--timeout", timeout]).unwrap();
            config.configure(&GooseDefaults::default()).unwrap();
            match config.validate() {
                Err(GooseError::InvalidOption { option, detail, .. }) => {
                    assert_eq!(option, "`configuration.timeout`");
                    assert_eq!(
                        detail,
                        "`configuration.timeout` must round to at least one millisecond: 0.0005 or more."
                    );
                }
                other => panic!("{}: {:?}", timeout, other),
            }
        }
        assert_eq!(configured_timeout("0.001"), Duration::from_millis(1));
    }

    /// The configuration `args` resolve to, with `defaults` set in code.
    fn resolve(args: &[&str], defaults: &GooseDefaults) -> GooseConfiguration {
        let mut config = GooseConfiguration::parse_args_default(args).unwrap();
        config.configure(defaults).unwrap();
        config
    }

    /// The defaults a load test sets in code with `set_default`.
    fn defaults_with<T>(key: GooseDefault, value: T) -> GooseDefaults
    where
        GooseAttack: GooseDefaultType<T>,
    {
        GooseAttack::initialize_with_config(GooseConfiguration::default())
            .unwrap()
            .set_default(key, value)
            .unwrap()
            .defaults
            .clone()
    }

    /// The option `validate` refuses, or a panic when it accepts the configuration.
    fn refused_option(config: &GooseConfiguration) -> String {
        match config.validate() {
            Err(GooseError::InvalidOption { option, .. }) => option,
            other => panic!("expected InvalidOption, got {:?}", other),
        }
    }

    /// `--dashboard-port 0` binds a port the system picks, not port 5118, and wins
    /// over `GooseDefault::DashboardPort`.
    #[test]
    fn explicit_dashboard_port_zero_is_kept() {
        let args = ["--dashboard", "--dashboard-port", "0"];
        let config = resolve(&args, &GooseDefaults::default());
        assert_eq!(as_json(&config)["dashboard_port"], 0);
        let config = resolve(&args, &defaults_with(GooseDefault::DashboardPort, 6000));
        assert_eq!(as_json(&config)["dashboard_port"], 0);
    }

    /// `--telnet-port 0` is refused, not replaced with port 5116.
    #[test]
    fn explicit_telnet_port_zero_is_refused() {
        let config = resolve(&["--telnet-port", "0"], &GooseDefaults::default());
        assert_eq!(refused_option(&config), "`configuration.telnet_port`");
    }

    /// `--websocket-port 0` is refused, not replaced with port 5117.
    #[test]
    fn explicit_websocket_port_zero_is_refused() {
        let config = resolve(
            &["--websocket", "--websocket-port", "0"],
            &GooseDefaults::default(),
        );
        assert_eq!(refused_option(&config), "`configuration.websocket_port`");
    }

    /// `--dashboard-max-clients 0` is refused, not replaced with 32.
    #[cfg(feature = "dashboard")]
    #[test]
    fn explicit_dashboard_max_clients_zero_is_refused() {
        let config = resolve(
            &["--dashboard", "--dashboard-max-clients", "0"],
            &GooseDefaults::default(),
        );
        assert_eq!(
            refused_option(&config),
            "`configuration.dashboard_max_clients`"
        );
    }

    /// `--run-time 0` undoes `GooseDefault::RunTime`, so the load test can run
    /// `--iterations` instead.
    #[test]
    fn command_line_run_time_zero_overrides_goose_default() {
        let defaults = defaults_with(GooseDefault::RunTime, 60);
        let config = resolve(&["--run-time", "0", "--iterations", "2"], &defaults);
        assert!(config.validate().is_ok(), "{:?}", config.validate());
        assert_eq!(as_json(&config)["run_time"], "0");
    }

    /// `--increase-time 0` undoes `GooseDefault::IncreaseTime`, so the load test can
    /// start users with `--increase-rate` instead.
    #[test]
    fn command_line_increase_time_zero_overrides_goose_default() {
        let defaults = defaults_with(GooseDefault::IncreaseTime, 10);
        let config = resolve(
            &[
                "--users",
                "2",
                "--increase-time",
                "0",
                "--increase-rate",
                "5",
            ],
            &defaults,
        );
        assert!(config.validate().is_ok(), "{:?}", config.validate());
        assert_eq!(as_json(&config)["increase_time"], "0");
    }

    /// `--decrease-time 0` undoes `GooseDefault::DecreaseTime`, so the load test can
    /// stop users with `--decrease-rate` instead.
    #[test]
    fn command_line_decrease_time_zero_overrides_goose_default() {
        let defaults = defaults_with(GooseDefault::DecreaseTime, 10);
        let config = resolve(
            &[
                "--users",
                "2",
                "--decrease-time",
                "0",
                "--decrease-rate",
                "5",
            ],
            &defaults,
        );
        assert!(config.validate().is_ok(), "{:?}", config.validate());
        assert_eq!(as_json(&config)["decrease_time"], "0");
    }

    /// `GooseDefault::Iterations` is applied, and `--iterations 0` still undoes it.
    #[test]
    fn goose_default_iterations_is_applied() {
        let defaults = defaults_with(GooseDefault::Iterations, 3);
        assert_eq!(as_json(&resolve(&[], &defaults))["iterations"], 3);
        let config = resolve(&["--iterations", "0"], &defaults);
        assert_eq!(as_json(&config)["iterations"], 0);
    }

    #[test]
    fn goose_default_keep_runs_is_applied() {
        let defaults = defaults_with(GooseDefault::KeepRuns, 3);
        assert_eq!(as_json(&resolve(&[], &defaults))["keep_runs"], 3);
        let config = resolve(&["--keep-runs", "0"], &defaults);
        assert_eq!(as_json(&config)["keep_runs"], 0);
    }

    #[test]
    fn keep_runs_needs_a_saved_run() {
        for args in [
            &["--keep-runs", "2"][..],
            &["--keep-runs", "2", "--no-metrics"][..],
            &["--keep-runs", "2", "--goose-log"][..],
        ] {
            let config = resolve(args, &GooseDefaults::default());
            assert_eq!(refused_option(&config), "`configuration.keep_runs`");
        }
        let config = resolve(
            &["--keep-runs", "2", "--report-file"],
            &GooseDefaults::default(),
        );
        assert!(config.validate().is_ok(), "{:?}", config.validate());
        let config = resolve(&["--keep-runs", "0"], &GooseDefaults::default());
        assert!(config.validate().is_ok(), "{:?}", config.validate());
    }

    /// `--throttle-requests 0` undoes `GooseDefault::ThrottleRequests`.
    #[test]
    fn command_line_throttle_requests_zero_overrides_goose_default() {
        let defaults = defaults_with(GooseDefault::ThrottleRequests, 25);
        assert_eq!(as_json(&resolve(&[], &defaults))["throttle_requests"], 25);
        let config = resolve(&["--throttle-requests", "0"], &defaults);
        assert_eq!(as_json(&config)["throttle_requests"], 0);
    }

    /// An empty file name for `flag` turns off the log a `GooseDefault` sets in code.
    fn empty_log_overrides_goose_default(flag: &str, field: &str, key: GooseDefault) {
        let path = std::env::temp_dir().join(format!("goose-{field}.log"));
        let path = path.to_string_lossy().into_owned();
        let defaults = defaults_with(key, path.as_str());
        assert_eq!(as_json(&resolve(&[], &defaults))[field], path.as_str());
        assert_eq!(as_json(&resolve(&[flag, ""], &defaults))[field], "");
    }

    /// `--goose-log ""` turns off a Goose log set with `GooseDefault::GooseLog`.
    #[test]
    fn command_line_empty_goose_log_overrides_goose_default() {
        empty_log_overrides_goose_default("--goose-log", "goose_log", GooseDefault::GooseLog);
    }

    /// `--request-log ""` turns off a request log set with `GooseDefault::RequestLog`.
    #[test]
    fn command_line_empty_request_log_overrides_goose_default() {
        empty_log_overrides_goose_default("--request-log", "request_log", GooseDefault::RequestLog);
    }

    /// `--transaction-log ""` turns off a transaction log set with
    /// `GooseDefault::TransactionLog`.
    #[test]
    fn command_line_empty_transaction_log_overrides_goose_default() {
        empty_log_overrides_goose_default(
            "--transaction-log",
            "transaction_log",
            GooseDefault::TransactionLog,
        );
    }

    /// `--scenario-log ""` turns off a scenario log set with `GooseDefault::ScenarioLog`.
    #[test]
    fn command_line_empty_scenario_log_overrides_goose_default() {
        empty_log_overrides_goose_default(
            "--scenario-log",
            "scenario_log",
            GooseDefault::ScenarioLog,
        );
    }

    /// `--error-log ""` turns off an error log set with `GooseDefault::ErrorLog`.
    #[test]
    fn command_line_empty_error_log_overrides_goose_default() {
        empty_log_overrides_goose_default("--error-log", "error_log", GooseDefault::ErrorLog);
    }

    /// `--debug-log ""` turns off a debug log set with `GooseDefault::DebugLog`.
    #[test]
    fn command_line_empty_debug_log_overrides_goose_default() {
        empty_log_overrides_goose_default("--debug-log", "debug_log", GooseDefault::DebugLog);
    }

    /// `--dashboard-auth-token ""` removes a token set with
    /// `GooseDefault::DashboardAuthToken`.
    #[test]
    fn command_line_empty_dashboard_auth_token_overrides_goose_default() {
        let defaults = defaults_with(GooseDefault::DashboardAuthToken, "secret");
        let args = ["--dashboard", "--dashboard-auth-token", ""];
        assert_eq!(
            as_json(&resolve(&args, &defaults))["dashboard_auth_token"],
            ""
        );
    }

    /// clap's own `try_parse_from` parses a command line as `parse_args_default` does.
    #[test]
    fn parser_parses_like_parse_args_default() {
        use clap::Parser;
        let parsed = GooseConfiguration::try_parse_from(["loadtest", "--users", "2"]).unwrap();
        let expected = GooseConfiguration::parse_args_default(&["--users", "2"]).unwrap();
        assert_eq!(as_json(&parsed), as_json(&expected));
    }

    /// The configuration `args` and `defaults` resolve to and validate as, or the
    /// reason it is refused.
    fn validated(
        args: &[&str],
        defaults: &GooseDefaults,
    ) -> Result<GooseConfiguration, GooseError> {
        let mut configuration =
            GooseConfiguration::parse_args_default(args).expect("the command line parses");
        configuration.configure(defaults)?;
        configuration.validate()?;
        Ok(configuration)
    }

    /// Why `result` was refused, or a panic when it was not.
    fn refused_detail(result: Result<GooseConfiguration, GooseError>) -> String {
        match result {
            Err(GooseError::InvalidOption { detail, .. }) => detail,
            other => panic!("{:?}", other),
        }
    }

    /// The defaults `set` gives a new `GooseAttack`.
    fn defaults_from(
        set: impl FnOnce(GooseAttack) -> Result<Box<GooseAttack>, GooseError>,
    ) -> GooseDefaults {
        let attack = GooseAttack::initialize_with_config(GooseConfiguration::default()).unwrap();
        set(attack).unwrap().defaults.clone()
    }

    /// The WebSocket Controller is off unless `--websocket` or
    /// `GooseDefault::WebSocket` turns it on, and only then gets its built in
    /// host and port.
    #[test]
    fn websocket_controller_is_off_unless_asked_for() {
        let off = validated(&[], &GooseDefaults::default()).unwrap();
        assert!(!off.websocket);
        assert_eq!(off.websocket_host, None);
        assert_eq!(off.websocket_port, None);
        assert!(off.no_websocket_warning().is_none());

        let defaults = defaults_from(|attack| attack.set_default(GooseDefault::WebSocket, true));
        for (args, defaults) in [
            (&["--websocket"][..], GooseDefaults::default()),
            (&[][..], defaults),
        ] {
            let on = validated(args, &defaults).unwrap();
            assert!(on.websocket, "{:?}", args);
            assert_eq!(on.websocket_host.as_deref(), Some(DEFAULT_CONTROLLER_HOST));
            assert_eq!(on.websocket_port, Some(DEFAULT_WEBSOCKET_PORT));
            assert!(on.no_websocket_warning().is_none());
        }
    }

    /// With no host given both Controllers listen on 127.0.0.1; a host from
    /// the command line or a `GooseDefault`, unspecified ones included, is
    /// kept.
    #[test]
    fn controllers_listen_on_loopback_unless_a_host_is_given() {
        assert_eq!(GooseConfiguration::default().telnet_host(), "127.0.0.1");
        assert_eq!(GooseConfiguration::default().websocket_host(), "127.0.0.1");
        let c = validated(&["--websocket"], &GooseDefaults::default()).unwrap();
        assert_eq!(c.telnet_host.as_deref(), Some("127.0.0.1"));
        assert_eq!(c.websocket_host.as_deref(), Some("127.0.0.1"));

        let c = validated(
            &[
                "--websocket",
                "--telnet-host",
                "0.0.0.0",
                "--websocket-host",
                "::",
            ],
            &GooseDefaults::default(),
        )
        .unwrap();
        assert_eq!(c.telnet_host.as_deref(), Some("0.0.0.0"));
        assert_eq!(c.websocket_host.as_deref(), Some("::"));

        let defaults = defaults_from(|attack| {
            attack
                .set_default(GooseDefault::TelnetHost, "0.0.0.0")?
                .set_default(GooseDefault::WebSocketHost, "10.1.2.3")
        });
        let c = validated(&["--websocket"], &defaults).unwrap();
        assert_eq!(c.telnet_host.as_deref(), Some("0.0.0.0"));
        assert_eq!(c.websocket_host.as_deref(), Some("10.1.2.3"));
    }

    /// `--no-websocket` and `GooseDefault::NoWebSocket`, from Goose 0.18, still
    /// parse and leave the WebSocket Controller off, with a warning.
    #[test]
    fn no_websocket_still_parses_and_warns() {
        let defaults = defaults_from(|attack| attack.set_default(GooseDefault::NoWebSocket, true));
        for (args, defaults) in [
            (&["--no-websocket"][..], GooseDefaults::default()),
            (&[][..], defaults),
        ] {
            let configuration = validated(args, &defaults).unwrap();
            assert!(!configuration.websocket, "{:?}", args);
            let warning = configuration.no_websocket_warning().unwrap();
            assert!(warning.contains("--websocket"), "{}", warning);
        }
    }

    /// Turning the WebSocket Controller on and off at once is refused, from the
    /// command line or from defaults.
    #[test]
    fn websocket_and_no_websocket_conflict() {
        let websocket = defaults_from(|attack| attack.set_default(GooseDefault::WebSocket, true));
        let no_websocket =
            defaults_from(|attack| attack.set_default(GooseDefault::NoWebSocket, true));
        for (args, defaults) in [
            (
                &["--websocket", "--no-websocket"][..],
                GooseDefaults::default(),
            ),
            (&["--no-websocket"][..], websocket),
            (&["--websocket"][..], no_websocket),
        ] {
            let detail = refused_detail(validated(args, &defaults));
            assert!(
                detail.contains("--no-websocket") && detail.contains("--websocket"),
                "{:?}: {}",
                args,
                detail
            );
        }
    }

    /// `--no-autostart` needs something to start the test; with telnet off,
    /// the refusal names `--websocket`, which is now off by default.
    #[test]
    fn no_autostart_without_a_controller_names_websocket() {
        let defaults = GooseDefaults::default();
        let detail = refused_detail(validated(&["--no-autostart", "--no-telnet"], &defaults));
        assert!(detail.contains("--websocket"), "{}", detail);
        assert!(detail.contains("--dashboard-control"), "{}", detail);
        validated(&["--no-autostart", "--no-telnet", "--websocket"], &defaults).unwrap();
        validated(&["--no-autostart"], &defaults).unwrap();
    }

    #[test]
    fn abort_delay_parses_like_run_time() {
        for (delay, secs) in [
            ("30", 30),
            ("30s", 30),
            ("2m", 120),
            ("1h30m", 5400),
            ("0", 0),
            ("1m30s", 90),
        ] {
            let configuration = validated(
                &["--threshold", "p95<1s", "--threshold-abort-delay", delay],
                &Default::default(),
            )
            .unwrap();
            assert_eq!(configuration.threshold_abort_delay_secs(), secs, "{delay}");
        }
        let defaults = defaults_from(|attack| {
            attack
                .set_default(GooseDefault::Threshold, "p95<1s")?
                .set_default(GooseDefault::ThresholdAbortDelay, 45)
        });
        let configuration = validated(&[], &defaults).unwrap();
        assert_eq!(configuration.threshold_abort_delay_secs(), 45);
        // The command line wins over a default.
        let configuration = validated(&["--threshold-abort-delay", "3"], &defaults).unwrap();
        assert_eq!(configuration.threshold_abort_delay_secs(), 3);
    }

    #[test]
    fn abort_delay_needs_a_threshold_that_can_abort() {
        let refused = refused_detail(validated(
            &["--threshold-abort-delay", "10s"],
            &Default::default(),
        ));
        assert!(
            refused.contains("needs a `configuration.threshold`"),
            "{}",
            refused
        );
        let refused = refused_detail(validated(
            &[
                "--threshold",
                "p95<1s",
                "--no-threshold-abort",
                "--threshold-abort-delay",
                "10s",
            ],
            &Default::default(),
        ));
        assert!(
            refused.contains("`configuration.no_threshold_abort`"),
            "{}",
            refused
        );
        let defaults =
            defaults_from(|attack| attack.set_default(GooseDefault::ThresholdAbortDelay, 5));
        assert!(validated(&[], &defaults).is_err());
        let refused = refused_detail(validated(
            &["--threshold-abort-delay", "1x"],
            &Default::default(),
        ));
        assert!(refused.contains("threshold_abort_delay"), "{}", refused);
    }

    #[test]
    fn thresholds_need_metrics() {
        let refused = refused_detail(validated(
            &["--threshold", "p95<1s", "--no-metrics"],
            &Default::default(),
        ));
        assert!(
            refused.contains("`configuration.no_metrics`"),
            "{}",
            refused
        );
        let defaults = defaults_from(|attack| attack.set_default(GooseDefault::Threshold, "rps>1"));
        assert!(validated(&["--no-metrics"], &defaults).is_err());
    }

    #[test]
    fn rules_from_the_command_line_and_from_defaults() {
        let defaults = defaults_from(|attack| {
            attack
                .set_default(GooseDefault::Threshold, "p95<500ms")?
                .set_default(GooseDefault::Threshold, "error-rate<1%")
        });
        // Two defaults are two rules.
        let configuration = validated(&[], &defaults).unwrap();
        let rules: Vec<String> = configuration
            .thresholds
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(rules, ["p95<500ms", "error-rate<1%"]);
        assert!(configuration.aborts_on_thresholds());
        // Command line rules replace the defaults.
        let configuration = validated(
            &["--threshold", "rps>=200", "--threshold", "max<2s"],
            &defaults,
        )
        .unwrap();
        let rules: Vec<String> = configuration
            .thresholds
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(rules, ["rps>=200", "max<2s"]);
        // --no-threshold-abort keeps the rules for the end of the run.
        let configuration = validated(&["--no-threshold-abort"], &defaults).unwrap();
        assert_eq!(configuration.thresholds.len(), 2);
        assert!(!configuration.aborts_on_thresholds());
        let defaults = defaults_from(|attack| {
            attack
                .set_default(GooseDefault::Threshold, "p95<500ms")?
                .set_default(GooseDefault::NoThresholdAbort, true)
        });
        assert!(!validated(&[], &defaults).unwrap().aborts_on_thresholds());
        // No rules, nothing to abort on.
        assert!(!validated(&[], &Default::default())
            .unwrap()
            .aborts_on_thresholds());
        // An invalid rule is refused before the load test, from either place.
        let refused = refused_detail(validated(&["--threshold", "p100<1s"], &Default::default()));
        assert!(refused.contains("less than 100"), "{}", refused);
        match GooseAttack::initialize_with_config(GooseConfiguration::default())
            .unwrap()
            .set_default(GooseDefault::Threshold, "p95")
        {
            Err(GooseError::InvalidOption { detail, .. }) => {
                assert!(detail.contains("no operator"))
            }
            Err(other) => panic!("{:?}", other),
            Ok(_) => panic!("p95 was taken"),
        }
    }

    /// `--pdf-print-html` is a report: the notes and `--no-granular-report`
    /// apply to it, `--no-metrics` refuses it, and it writes no JSON for
    /// `--report-graph-data`.
    #[test]
    fn pdf_print_html_is_a_report() {
        let print = ["--pdf-print-html", "print.html"];
        for extra in [&["--notes", "a note"][..], &["--no-granular-report"]] {
            assert!(
                validated(&[&print[..], extra].concat(), &Default::default()).is_ok(),
                "{:?}",
                extra
            );
        }
        assert_eq!(
            refused_detail(validated(
                &[&print[..], &["--no-metrics"]].concat(),
                &Default::default()
            )),
            "`configuration.pdf_print_html` can not be set with `configuration.no_metrics`."
        );
        assert!(refused_detail(validated(
            &[&print[..], &["--report-graph-data"]].concat(),
            &Default::default()
        ))
        .contains("needs a report"));
    }

    /// `--throttle-requests 0` is no throttle, so it leaves every `rps` rule
    /// reachable, from the command line and in code; a throttle still refuses
    /// the rules above it.
    #[test]
    fn throttle_of_zero_refuses_no_rps_rule() {
        assert!(validated(
            &["--throttle-requests", "0", "--threshold", "rps>=1000"],
            &Default::default()
        )
        .is_ok());
        let defaults = defaults_from(|attack| {
            attack
                .set_default(GooseDefault::ThrottleRequests, 0)?
                .set_default(GooseDefault::Threshold, "rps>=1000")
        });
        assert!(validated(&[], &defaults).is_ok());
        let refused = refused_detail(validated(
            &["--throttle-requests", "100", "--threshold", "rps>=200"],
            &Default::default(),
        ));
        assert!(
            refused.contains("`configuration.throttle_requests`"),
            "{}",
            refused
        );
    }

    /// A rule that can never pass is refused before any user starts, from the
    /// command line and from `GooseDefault::Threshold`, and so is an `rps` rule
    /// that `--throttle-requests` keeps the run from reaching.
    #[test]
    fn impossible_rules_are_refused() {
        // (rules, throttle, refused because)
        let cases: &[(&str, Option<&str>, &str)] = &[
            ("p95<0", None, "it can never pass; no response time"),
            ("error-rate>100%", None, "it can never pass; no error rate"),
            ("rps<=0", None, "it can never pass; a rate"),
            ("rps>=200", Some("100"), "`configuration.throttle_requests`"),
            ("rps>100", Some("100"), "`configuration.throttle_requests`"),
            (
                "rps>100.5",
                Some("100"),
                "`configuration.throttle_requests`",
            ),
            (
                "rps>=100.5 for GET /",
                Some("100"),
                "`configuration.throttle_requests`",
            ),
        ];
        for &(rule, throttle, because) in cases {
            let mut args = vec!["--threshold", rule];
            if let Some(throttle) = throttle {
                args.extend(["--throttle-requests", throttle]);
            }
            let refused = refused_detail(validated(&args, &Default::default()));
            assert!(refused.contains(because), "{}: {}", rule, refused);
            assert!(
                refused.starts_with(&format!("threshold {rule:?}: ")),
                "{}",
                refused
            );

            // The same rule set in code.
            let defaults = match GooseAttack::initialize_with_config(GooseConfiguration::default())
                .unwrap()
                .set_default(GooseDefault::Threshold, rule)
            {
                Ok(attack) => attack,
                // A rule that can never pass is refused by set_default itself.
                Err(GooseError::InvalidOption { detail, .. }) => {
                    assert!(detail.contains(because), "{}: {}", rule, detail);
                    assert!(throttle.is_none(), "{}", rule);
                    continue;
                }
                Err(other) => panic!("{}: {:?}", rule, other),
            };
            let throttle = throttle.expect("only a throttled rule parses");
            let defaults = defaults
                .set_default(
                    GooseDefault::ThrottleRequests,
                    throttle.parse::<usize>().unwrap(),
                )
                .unwrap()
                .defaults
                .clone();
            let refused = refused_detail(validated(&[], &defaults));
            assert!(refused.contains(because), "{}: {}", rule, refused);
        }

        // A rate the throttle allows is accepted, up to exactly the throttle.
        for rule in ["rps>=100", "rps>99.9", "rps<=200", "rps>=100 for GET /"] {
            validated(
                &["--threshold", rule, "--throttle-requests", "100"],
                &Default::default(),
            )
            .unwrap_or_else(|e| panic!("{}: {:?}", rule, e));
        }
        let defaults = defaults_from(|attack| {
            attack
                .set_default(GooseDefault::Threshold, "rps>=100")?
                .set_default(GooseDefault::ThrottleRequests, 100)
        });
        validated(&[], &defaults).unwrap();
    }

    /// Goose warns when thresholds could stop the run but its test plan never
    /// enters Maintain, so no rule is checked until the end, and when an `rps`
    /// rule, which counts only Maintain, can't pass.
    #[test]
    fn a_test_plan_that_never_holds_is_warned_about() {
        let warning = |args: &[&str]| {
            validated(args, &Default::default())
                .unwrap()
                .threshold_plan_warning()
        };
        let never_holds = ["--threshold", "p95<1s", "--test-plan", "10,5s;20,5s;0,5s"];
        let message = warning(&never_holds).expect("a plan that never holds warns");
        assert!(
            message.contains("no threshold can stop this run"),
            "{}",
            message
        );
        assert!(message.contains("judged when it ends"), "{}", message);
        // A step that keeps its users is a hold, and so is a last step with users.
        for plan in ["10,5s;10,5s;0,5s", "10,5s;20,5s", "10,5s;20,5s;20,1m;0,0"] {
            assert_eq!(
                warning(&["--threshold", "p95<1s", "--test-plan", plan]),
                None,
                "{plan}"
            );
        }
        // A users ramp holds while its run time lasts, and until stopped without one.
        assert_eq!(warning(&["--threshold", "p95<1s", "--users", "5"]), None);
        assert_eq!(
            warning(&["--threshold", "p95<1s", "--users", "5", "--run-time", "10s"]),
            None
        );
        // Ramping up straight into a ramp down never holds.
        assert!(warning(&[
            "--threshold",
            "p95<1s",
            "--users",
            "5",
            "--decrease-time",
            "5s"
        ])
        .is_some());
        // An `rps` rule can't pass without a hold, with or without abort.
        let plan = ["--test-plan", "10,5s;20,5s;0,5s", "--threshold", "rps>=1"];
        let message = warning(&plan).expect("an rps rule without a hold warns");
        assert!(
            message.contains("no threshold can stop this run"),
            "{}",
            message
        );
        assert!(message.contains("its rps rules can't pass"), "{}", message);
        let message = warning(&[&plan[..], &["--no-threshold-abort"]].concat())
            .expect("an rps rule without a hold warns under --no-threshold-abort");
        assert_eq!(
            message,
            "the test plan never holds its users steady, so its rps rules can't pass, as they count only the time spent holding users steady."
        );
        assert!(!message.contains("no threshold can stop"), "{}", message);
        // Nothing to warn about when no threshold can stop the run and none is
        // an `rps` rule.
        let plan = ["--test-plan", "10,5s;0,5s"];
        assert_eq!(warning(&plan), None);
        assert_eq!(
            warning(
                &[
                    &plan[..],
                    &["--threshold", "p95<1s", "--no-threshold-abort"]
                ]
                .concat()
            ),
            None
        );
    }
}
