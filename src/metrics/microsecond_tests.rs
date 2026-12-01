//! Response times kept in microseconds: the bucket scheme's error bound,
//! percentile accuracy, merging, display, old reports as baselines and
//! minimums under a millisecond (#585, #737, #366).

use super::buckets::{bucket_end, bucket_index, bucket_value};
use super::common::{
    load_baseline_file, prepare_data_with_baseline, LoadedReport, ReportData, ReportOptions,
    GOOSE_0_18_REPORT,
};
use super::dashboard_snapshot::{
    build_dashboard_snapshot, DashboardSnapshotInput, SeriesWindow, SnapshotReport,
    SnapshotSettings,
};
use super::millis::{format_micros, Millis};
use super::*;
use crate::goose::{GooseMethod, GooseUser, TransactionName};
use crate::metrics::coordinated_omission::CoordinatedOmissionMetrics;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

/// The default `--timeout`, 60 seconds, in microseconds.
const DEFAULT_TIMEOUT_US: u64 = 60_000_000;

/// A small seeded generator (SplitMix64), so every run draws the same times.
struct Seeded(u64);

impl Seeded {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[low, high]`.
    fn between(&mut self, low: u64, high: u64) -> u64 {
        low + self.next_u64() % (high - low + 1)
    }

    /// Uniform in `(0, 1)`.
    fn unit(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }

    /// Standard normal, by Box Muller.
    fn normal(&mut self) -> f64 {
        let (u, v) = (self.unit(), self.unit());
        (-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()
    }
}

/// A time in microseconds kept between 1 µs and the default timeout.
fn clamp_us(us: f64) -> u64 {
    (us.round() as u64).clamp(1, DEFAULT_TIMEOUT_US)
}

fn lognormal(count: usize, seed: u64) -> Vec<u64> {
    let mut rng = Seeded(seed);
    // A median of 20 ms, most times from about 2 ms to 200 ms.
    (0..count)
        .map(|_| clamp_us((20_000f64.ln() + rng.normal()).exp()))
        .collect()
}

fn bimodal(count: usize, seed: u64) -> Vec<u64> {
    let mut rng = Seeded(seed);
    (0..count)
        .map(|i| {
            if i % 2 == 0 {
                clamp_us(300.0 + 30.0 * rng.normal())
            } else {
                clamp_us(40_000.0 + 4_000.0 * rng.normal())
            }
        })
        .collect()
}

fn uniform(count: usize, seed: u64) -> Vec<u64> {
    let mut rng = Seeded(seed);
    (0..count).map(|_| rng.between(1, 5_000_000)).collect()
}

/// Timing data holding `times`, in microseconds, recorded one by one.
fn recorded(times: &[u64]) -> GooseRequestMetricTimingData {
    let mut data = GooseRequestMetricTimingData::default();
    for &us in times {
        data.record_time_us(us);
    }
    data
}

/// The time `percent` of `times` finished within, from the times themselves:
/// the one at that rank once sorted, as Goose ranks a percentile.
fn exact_percentile(sorted: &[u64], percent: f32) -> u64 {
    let rank = ((sorted.len() as f32 * percent).round() as usize).max(1);
    sorted[rank - 1]
}

fn within_one_percent(value: u64, expected: u64) -> bool {
    (value as f64 - expected as f64).abs() <= expected as f64 * 0.01
}

/// The bucket for `us` reports a value within 1/128 of `us`; that value
/// falls in the same bucket, so the bucket reports it unchanged.
fn assert_bucket_holds(us: u64) {
    let value = bucket_value(us);
    assert!(
        value.abs_diff(us) * 128 <= us,
        "{} µs is reported as {} µs, more than 1/128 off",
        us,
        value
    );
    assert_eq!(
        bucket_index(value),
        bucket_index(us),
        "the value {value} µs of the bucket of {us} µs is in another bucket"
    );
    assert_eq!(bucket_value(value), value, "{us} µs: value is not stable");
}

#[test]
fn bucket_error_bound_from_one_microsecond_to_the_default_timeout() {
    // Every microsecond to 100 ms.
    let mut previous = bucket_index(0);
    for us in 1..=100_000 {
        assert_bucket_holds(us);
        let index = bucket_index(us);
        assert!(index >= previous, "bucket index falls at {} µs", us);
        previous = index;
    }

    // A million times from 100 ms to the default timeout.
    let mut rng = Seeded(585);
    let mut drawn: Vec<u64> = (0..1_000_000)
        .map(|_| rng.between(100_000, DEFAULT_TIMEOUT_US))
        .collect();
    for &us in &drawn {
        assert_bucket_holds(us);
    }
    drawn.sort_unstable();
    for pair in drawn.windows(2) {
        assert!(
            bucket_index(pair[0]) <= bucket_index(pair[1]),
            "bucket index falls between {} and {} µs",
            pair[0],
            pair[1]
        );
    }

    // Each boundary, and the times either side of it: a bucket ends where
    // the next index begins.
    assert_eq!(bucket_value(0), 0);
    let mut start = 0;
    while start <= DEFAULT_TIMEOUT_US {
        let end = bucket_end(start);
        assert!(end > start, "the bucket from {} µs is empty", start);
        assert_eq!(bucket_index(end), bucket_index(start) + 1);
        assert_eq!(bucket_index(end - 1), bucket_index(start));
        for us in [end - 1, end, end + 1] {
            if us > 0 {
                assert_bucket_holds(us);
            }
        }
        start = end;
    }
}

/// The bucket boundaries around 1 ms and 10 ms.
#[test]
fn bucket_boundaries_of_the_log_linear_scheme() {
    use super::buckets::bucket_floor;
    // 8 µs wide just under 1 ms, 16 µs from 1,024 µs and 128 µs around
    // 10 ms.
    assert_eq!((bucket_floor(999), bucket_end(999)), (992, 1_000));
    assert_eq!((bucket_floor(1_000), bucket_end(1_000)), (1_000, 1_008));
    assert_eq!((bucket_floor(1_010), bucket_end(1_010)), (1_008, 1_016));
    assert_eq!((bucket_floor(1_024), bucket_end(1_024)), (1_024, 1_040));
    assert_eq!(bucket_floor(9_990), 9_984);
    assert_eq!(bucket_floor(10_000), 9_984);
    assert_eq!((bucket_floor(10_010), bucket_end(10_010)), (9_984, 10_112));
    for us in [999, 1_000, 1_010, 2_200, 2_500, 9_990, 10_000, 10_010] {
        assert_bucket_holds(us);
    }
    // Shown as hundredths up to 10 ms, from buckets at most 1/128 off: 9.99 ms
    // is in the 9.984 to 10.112 ms bucket and reads 10.
    let shown: f64 = Millis(bucket_value(9_990)).to_string().parse().unwrap();
    assert!((shown - 9.99).abs() <= 9.99 * 0.01, "{}", shown);
    assert_eq!(Millis(10_000).to_string(), "10");
}

/// A JSON report holds each request's buckets once, in `times_us`, with no
/// whole millisecond `times` map beside them.
#[test]
fn json_report_writes_each_bucket_once() {
    let metrics = request_metrics(&[("GET /", &[400, 2_350, 37_999])]);
    let raw = serde_json::to_value(&metrics.requests["GET /"].raw_data).unwrap();
    assert!(raw.get("times").is_none(), "{}", raw);
    assert_eq!(raw["times_us"].as_object().unwrap().len(), 3);
    let mut scenario = ScenarioMetricAggregate::new(0, Arc::from("Scenario"));
    scenario.update_us(700, 0);
    let scenario = serde_json::to_value(&scenario).unwrap();
    assert!(scenario.get("times").is_none(), "{}", scenario);
    assert_eq!(scenario["times_us"].as_object().unwrap().len(), 1);
}

/// The raw timing data of a JSON report holds microseconds only: each
/// request's, its coordinated omission data's, each transaction's and each
/// scenario's buckets in `times_us`, and its fastest, slowest and total in
/// microseconds, with no whole millisecond `times` map, minimum, maximum or
/// total beside them.
#[test]
fn raw_timing_data_writes_microseconds_only() {
    let metrics = sub_millisecond_metrics_with_coordinated_omission();
    let report = report_json(&report_of(&metrics, None));
    let raw = &report["raw_metrics"];
    let mut entries: Vec<(String, &serde_json::Value)> = Vec::new();
    for (key, request) in raw["requests"].as_object().unwrap() {
        entries.push((format!("{key} raw_data"), &request["raw_data"]));
        if !request["coordinated_omission_data"].is_null() {
            entries.push((
                format!("{key} coordinated_omission_data"),
                &request["coordinated_omission_data"],
            ));
        }
    }
    let request_fields = [
        "counter",
        "maximum_time_us",
        "minimum_time_us",
        "times_us",
        "total_time_us",
    ];
    assert_eq!(entries.len(), 3, "{}", raw);
    for (entry, data) in &entries {
        let mut fields: Vec<&str> = data
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort();
        assert_eq!(fields, request_fields, "{}", entry);
    }
    let run_fields = [
        "counter",
        "max_time_us",
        "min_time_us",
        "times_us",
        "total_time_us",
    ];
    let transaction = &raw["transactions"][0][0];
    let scenario = &raw["scenarios"][0];
    for (entry, data) in [("transaction", transaction), ("scenario", scenario)] {
        for field in run_fields {
            assert!(data.get(field).is_some(), "{} {}: {}", entry, field, data);
        }
        for field in ["times", "min_time", "max_time", "total_time"] {
            assert!(data.get(field).is_none(), "{} {}: {}", entry, field, data);
        }
    }
    assert!(transaction["times_us"].as_object().unwrap().len() == 3);
}

/// `GooseMetrics` serializes as the Controller's `metrics-json` and the
/// WebSocket Controller's `metrics` send it, unchanged: each timing data's
/// whole milliseconds beside its microseconds. Only the JSON report leaves
/// the whole milliseconds out.
#[test]
fn controller_metrics_json_keeps_whole_milliseconds() {
    let metrics = sub_millisecond_metrics_with_coordinated_omission();
    let json = serde_json::to_value(&metrics).unwrap();
    let request = &json["requests"]["GET /about"];
    for data in [&request["raw_data"], &request["coordinated_omission_data"]] {
        let mut fields: Vec<&str> = data
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort();
        assert_eq!(
            fields,
            [
                "counter",
                "maximum_time",
                "maximum_time_us",
                "minimum_time",
                "minimum_time_us",
                "times_us",
                "total_time",
                "total_time_us"
            ],
            "{}",
            data
        );
    }
    assert_eq!(request["raw_data"]["maximum_time"], 1);
    assert_eq!(request["raw_data"]["maximum_time_us"], 1_240);
    for data in [&json["transactions"][0][0], &json["scenarios"][0]] {
        for field in ["min_time", "max_time", "total_time", "counter", "times_us"] {
            assert!(data.get(field).is_some(), "{}: {}", field, data);
        }
    }
    assert_eq!(json["scenarios"][0]["max_time"], 1);
    assert_eq!(json["scenarios"][0]["max_time_us"], 1_870);
}

/// Every time in every row of the JSON report `report` is an integer number
/// of microseconds under a name ending `_us`: each minimum, maximum,
/// percentile, average and standard deviation, in all five row types. A
/// scenario's heading row in the transactions table has no times, so its
/// average is `null`.
fn assert_rows_write_microseconds_only(report: &serde_json::Value) {
    let tables = [
        "raw_request_metrics",
        "raw_response_metrics",
        "co_request_metrics",
        "co_response_metrics",
        "transaction_metrics",
        "scenario_metrics",
    ];
    for table in tables {
        let rows = report[table]
            .as_array()
            .unwrap_or_else(|| panic!("{} has no rows", table));
        assert!(!rows.is_empty(), "{}", table);
        for row in rows {
            for (field, value) in row.as_object().unwrap() {
                if !(field.starts_with("response_time") || field.starts_with("percentile")) {
                    continue;
                }
                assert!(field.ends_with("_us"), "{} {}: {}", table, field, row);
                let heading = row["is_scenario"] == true;
                assert!(
                    value.is_u64() || (heading && value.is_null()),
                    "{} {}: {}",
                    table,
                    field,
                    row
                );
            }
        }
    }
    for (table, fields) in [
        ("raw_request_metrics", &["response_time_average_us"][..]),
        (
            "co_request_metrics",
            &[
                "response_time_average_us",
                "response_time_standard_deviation_us",
            ][..],
        ),
        ("transaction_metrics", &["response_time_average_us"][..]),
        ("scenario_metrics", &["response_time_average_us"][..]),
    ] {
        for row in report[table].as_array().unwrap() {
            for field in fields {
                assert!(row.get(*field).is_some(), "{} {}: {}", table, field, row);
                assert!(
                    row.get(field.trim_end_matches("_us")).is_none(),
                    "{} {}: {}",
                    table,
                    field,
                    row
                );
            }
        }
    }
}

/// A JSON report from this build writes each average, in all five row
/// types, as an integer number of microseconds under
/// `response_time_average_us`, and no `response_time_average`; the response
/// rows have no average, and write their percentiles the same way.
#[test]
fn a_report_writes_each_average_as_integer_microseconds() {
    let metrics = sub_millisecond_metrics_with_coordinated_omission();
    let configuration = crate::GooseConfiguration::default();
    let record = crate::runs::RunRecord::default();
    let graph_data = crate::graph::GraphData::new();
    let source = report_source(&metrics, &configuration, &record, &graph_data);
    let mut json = Vec::new();
    source.write_json(&mut json, None).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_rows_write_microseconds_only(&report);
    let text = String::from_utf8(json).unwrap();
    assert!(!text.contains("\"response_time_average\""), "{}", text);
    assert!(
        !text.contains("\"response_time_standard_deviation\""),
        "{}",
        text
    );
    let aggregated = report["raw_request_metrics"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(aggregated["name"], "Aggregated");
    // 17 measured times totalling 11,230 µs: 660.59 µs, rounded to 661.
    assert_eq!(aggregated["response_time_average_us"], 661);
}

/// The average a JSON report writes is the mean of the microseconds,
/// rounded to the nearest microsecond, half up, worked out from the total
/// and the count.
#[test]
fn response_time_average_us_is_the_rounded_mean() {
    // (times, mean): 1.5 and 10.5 round up, 1.33 down and 2.67 up.
    for (times, mean) in [
        (&[1, 2][..], 2),
        (&[10, 11][..], 11),
        (&[1, 1, 2][..], 1),
        (&[2, 3, 3][..], 3),
        (&[400, 2_350, 37_999][..], 13_583),
        (&[999_999, 1_000_000][..], 1_000_000),
    ] {
        assert_eq!(recorded(times).average_us_or_zero(), mean, "{:?}", times);
        assert_eq!(
            mean_us(times.iter().sum(), times.len()),
            mean,
            "{:?}",
            times
        );
        let metrics = request_metrics(&[("GET /", times)]);
        let report = report_json(&report_of(&metrics, None));
        for row in report["raw_request_metrics"].as_array().unwrap() {
            assert_eq!(
                row["response_time_average_us"], mean,
                "{:?}: {}",
                times, row
            );
        }
    }
    assert_eq!(
        GooseRequestMetricTimingData::default().average_us_or_zero(),
        0
    );
    // The transaction's 590, 640 and 720 µs average 650; the scenario's
    // 1,230 and 1,870 µs average 1,550.
    let report = report_json(&report_of(&sub_millisecond_metrics(), None));
    let transaction = report["transaction_metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "index")
        .unwrap();
    assert_eq!(transaction["response_time_average_us"], 650);
    assert_eq!(
        report["scenario_metrics"][0]["response_time_average_us"],
        1_550
    );
    // The coordinated omission standard deviation: mitigated times averaging
    // 1,150 µs against measured times averaging 650 µs differ by 500 µs, a
    // standard deviation of 500 / 2^0.5, 353.55 µs, rounded to 354.
    let measured = recorded(&[650; 10]);
    let mitigated = recorded(&[1_150; 10]);
    assert_eq!(standard_deviation_us(&measured, &mitigated), 354);
    assert_eq!(standard_deviation_us(&mitigated, &measured), 354);
    // Without measured times, the measured mean is 0: 1,150 / 2^0.5.
    assert_eq!(
        standard_deviation_us(&GooseRequestMetricTimingData::default(), &mitigated),
        813
    );
}

#[test]
fn sub_millisecond_request_is_kept_and_shown() {
    let data = recorded(&[400]);
    assert_eq!(data.minimum_time_us, 400);
    assert_eq!(data.maximum_time_us, 400);
    assert_eq!(data.counter, 1);
    let p50 = data.percentile_us(0.5);
    assert!(p50 < 1000 && within_one_percent(p50, 400), "p50 {}", p50);
    assert_eq!(Millis(400).to_string(), "0.4");
    assert_eq!(format_micros(400, false), "0.4");

    // Through the report: minimum 0.4, not 1, and the JSON row writes it in
    // microseconds only.
    let metrics = request_metrics(&[("GET /", &[400])]);
    let report = report_of(&metrics, None);
    let row = &report.raw_request_metrics[0];
    assert_eq!(row.response_time_minimum.to_string(), "0.4");
    assert_eq!(row.response_time_maximum.to_string(), "0.4");
    assert_eq!(
        format!("{:.2}", row.response_time_average.value().0),
        "0.40"
    );
    let json = serde_json::to_value(row).unwrap();
    assert_eq!(json["response_time_minimum_us"], 400);
    assert_eq!(json["response_time_maximum_us"], 400);
    assert_time_fields(&json, REQUEST_TIMES, false, true);
    assert_eq!(
        report.raw_response_metrics[0].percentile_50.to_string(),
        "0.4"
    );

    // The HTML row and the console table show it too.
    let html = crate::report::raw_request_metrics_row(row.clone());
    assert!(html.contains("<td>0.4</td>"), "{}", html);
    let cells = console_response_time_cells(&metrics, "GET /");
    assert_eq!(cells, ["GET /", "0.4", "0.4", "0.4", "0.4"]);
}

#[test]
fn two_point_two_and_two_point_five_milliseconds_are_told_apart() {
    // #366.
    let a = recorded(&[2_200; 100]);
    let b = recorded(&[2_500; 100]);
    let (pa, pb) = (a.percentile_us(0.5), b.percentile_us(0.5));
    assert_ne!(pa, pb);
    assert!(within_one_percent(pa, 2_200), "{}", pa);
    assert!(within_one_percent(pb, 2_500), "{}", pb);
    let metrics = request_metrics(&[("GET /a", &[2_200; 100]), ("GET /b", &[2_500; 100])]);
    let report = report_of(&metrics, None);
    assert_eq!(
        report.raw_response_metrics[0].percentile_95.to_string(),
        "2.2"
    );
    assert_eq!(
        report.raw_response_metrics[1].percentile_95.to_string(),
        "2.5"
    );
}

#[test]
fn one_point_four_and_one_point_six_seconds_are_told_apart() {
    // #737: 1.4 s and 1.6 s were stored as 1000 and 2000 ms.
    let spread = |center: u64| -> Vec<u64> {
        (0..201)
            .map(|i| center - 10_000 + i * 100)
            .collect::<Vec<u64>>()
    };
    let (slow, slower) = (spread(1_400_000), spread(1_600_000));
    let metrics = request_metrics(&[("GET /slow", &slow), ("GET /slower", &slower)]);
    let report = report_of(&metrics, None);
    let p50 = |row: usize| {
        serde_json::to_value(&report.raw_response_metrics[row]).unwrap()["percentile_50_us"]
            .as_u64()
            .unwrap()
    };
    let (a, b) = (p50(0), p50(1));
    assert_ne!(a, b);
    for value in [a, b] {
        assert!(value != 1_000_000 && value != 2_000_000, "p50 {}", value);
    }
    assert!(within_one_percent(a, 1_400_000), "{}", a);
    assert!(within_one_percent(b, 1_600_000), "{}", b);
}

/// 37,999 µs prints rounded, as 38, and serializes as 37999 microseconds,
/// under the `_us` name only.
#[test]
fn thirty_seven_point_999_milliseconds_prints_38_and_serializes_as_37_999_microseconds() {
    let metrics = request_metrics(&[("GET /", &[37_000, 37_999])]);
    let report = report_of(&metrics, None);
    let row = &report.raw_request_metrics[0];
    assert_eq!(row.response_time_minimum.to_string(), "37");
    assert_eq!(row.response_time_maximum.to_string(), "38");
    assert_eq!(Millis(37_999).to_string(), "38");
    let json = serde_json::to_value(row).unwrap();
    assert_eq!(json["response_time_minimum_us"], 37_000);
    assert_eq!(json["response_time_maximum_us"], 37_999);
    assert_time_fields(&json, REQUEST_TIMES, false, true);
    let percentiles = serde_json::to_value(&report.raw_response_metrics[0]).unwrap();
    let p100 = percentiles["percentile_100_us"].as_u64().unwrap();
    assert!(within_one_percent(p100, 37_999), "{}", p100);
    assert_time_fields(&percentiles, RESPONSE_TIMES, false, true);
}

#[test]
fn percentiles_from_the_buckets_are_within_one_percent() {
    for (name, mut times) in [
        ("lognormal", lognormal(100_000, 1)),
        ("bimodal", bimodal(100_000, 2)),
        ("uniform", uniform(100_000, 3)),
    ] {
        let data = recorded(&times);
        times.sort_unstable();
        for percent in [0.5, 0.9, 0.95, 0.99, 0.999] {
            let exact = exact_percentile(&times, percent);
            let got = data.percentile_us(percent);
            assert!(
                within_one_percent(got, exact),
                "{} p{}: {} µs from the buckets, {} µs exactly",
                name,
                percent,
                got,
                exact
            );
        }
    }
}

#[test]
fn merging_batches_equals_recording_once() {
    // With times of 0 µs, which have a bucket of their own.
    let mut times = lognormal(10_000, 4);
    for at in (0..times.len()).step_by(97) {
        times[at] = 0;
    }
    let whole = recorded(&times);
    for per_batch in [1, 4, 64] {
        let mut merged = GooseRequestMetricTimingData::default();
        for batch in times.chunks(per_batch) {
            // As a user's batch records them: in the order they came.
            let mut pushed = GooseRequestMetricTimingData::default();
            for &us in batch {
                pushed.record_time_us_unsorted(us);
            }
            merged.merge(&pushed);
        }
        assert_eq!(merged, whole, "{per_batch} per batch");
        assert_eq!(merged.times_us, whole.times_us);
        assert_eq!(merged.minimum_time_us, whole.minimum_time_us);
        assert_eq!(merged.maximum_time_us, whole.maximum_time_us);
        assert_eq!(merged.total_time_us, whole.total_time_us);
        for percent in [0.5, 0.9, 0.99, 1.0] {
            assert_eq!(merged.percentile_us(percent), whole.percentile_us(percent));
        }
    }
}

/// The path of the report `fixture` in tests/fixtures.
fn fixture_path(fixture: &str) -> String {
    format!("{}/tests/fixtures/{fixture}", env!("CARGO_MANIFEST_DIR"))
}

/// The JSON report a run writes of `data`: its tables, with the record of
/// its run, which gives it `goose_version`.
fn report_json(data: &ReportData) -> serde_json::Value {
    let mut json = serde_json::to_value(data).unwrap();
    json["goose_version"] = env!("CARGO_PKG_VERSION").into();
    json
}

/// `--baseline-file`, `--render-report` and the dashboard's compare each
/// refuse the report `fixture` with the one error for a report from Goose
/// 0.18 or earlier, which gives the command that converts it.
fn assert_refused_as_goose_0_18(fixture: &str) {
    let path = fixture_path(fixture);
    match load_baseline_file(&path) {
        Err(crate::GooseError::InvalidOption { option, detail, .. }) => {
            assert_eq!(option, "--baseline-file");
            assert_eq!(detail, GOOSE_0_18_REPORT);
        }
        other => panic!("{} as a baseline: {:?}", fixture, other),
    }
    match LoadedReport::read(std::path::Path::new(&path)) {
        Err(error) => assert_eq!(error, GOOSE_0_18_REPORT),
        Ok(_) => panic!("{} was rendered", fixture),
    }
    #[cfg(feature = "dashboard")]
    {
        let current = fixture_path("report-0.19.0.json");
        let compared = super::common::compare_reports(
            std::path::Path::new(&current),
            "current",
            std::path::Path::new(&path),
            "old",
        );
        assert_eq!(compared.unwrap_err(), GOOSE_0_18_REPORT);
    }
    assert!(
        GOOSE_0_18_REPORT.contains("--render-report <old.json> --report-file <new.json>"),
        "{}",
        GOOSE_0_18_REPORT
    );
}

/// A report from Goose 0.19.0 or later whose raw timing data has an entry
/// without `times_us` is refused, the error naming the entry's table and
/// key: timing data is read from `times_us` only, never from whole
/// millisecond `times`.
#[test]
fn a_timing_data_entry_without_times_us_is_refused_naming_it() {
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(fixture_path("report-0.20.json")).unwrap())
            .unwrap();
    let mut with_co_data = report.clone();
    let mut co_data = with_co_data["raw_metrics"]["requests"]["GET /"]["raw_data"].clone();
    co_data.as_object_mut().unwrap().remove("times_us");
    with_co_data["raw_metrics"]["requests"]["GET /"]["coordinated_omission_data"] = co_data;
    let cases: [(serde_json::Value, &[&str], &str); 4] = [
        (
            report.clone(),
            &["raw_metrics", "requests", "GET /", "raw_data"],
            r#"raw_metrics.requests "GET /" raw_data has no times_us"#,
        ),
        (
            with_co_data,
            &[],
            r#"raw_metrics.requests "GET /" coordinated_omission_data has no times_us"#,
        ),
        (
            report.clone(),
            &["raw_metrics", "transactions", "0", "0"],
            r#"raw_metrics.transactions "0.0" has no times_us"#,
        ),
        (
            report.clone(),
            &["raw_metrics", "scenarios", "0"],
            r#"raw_metrics.scenarios "0" has no times_us"#,
        ),
    ];
    for (mut json, entry, expected) in cases {
        if !entry.is_empty() {
            let mut target = &mut json;
            for key in entry {
                target = match key.parse::<usize>() {
                    Ok(index) => &mut target[index],
                    Err(_) => &mut target[*key],
                };
            }
            assert!(
                target.as_object_mut().unwrap().remove("times_us").is_some(),
                "{:?}",
                entry
            );
        }
        let text = json.to_string();
        match LoadedReport::parse(&text) {
            Err(error) => assert_eq!(error.describe(|e| e.to_string()), expected),
            Ok(_) => panic!("{} was read", expected),
        }
        let path = std::env::temp_dir().join(format!(
            "goose-no-times-us-{}-{}.json",
            std::process::id(),
            expected.len()
        ));
        std::fs::write(&path, &text).unwrap();
        let baseline = load_baseline_file(&path);
        std::fs::remove_file(&path).unwrap();
        match baseline {
            Err(crate::GooseError::InvalidOption { detail, .. }) => {
                assert!(detail.contains(expected), "{}", detail)
            }
            other => panic!("{} as a baseline: {:?}", expected, other),
        }
    }
}

#[test]
fn a_0_18_1_report_is_refused() {
    assert_refused_as_goose_0_18("report-0.18.1.json");
}

/// A report from main before Goose 0.19.0 kept microseconds, which, as a
/// 0.18 report, has no `goose_version`.
#[test]
fn a_report_from_main_before_microseconds_is_refused() {
    assert_refused_as_goose_0_18("report-main.json");
}

/// A 0.19 report of a run with no requests, transactions or scenarios has
/// no `times_us`, as a 0.18 report has none; its `goose_version` tells them
/// apart, so it is read, not refused. Without `goose_version` it is refused.
#[test]
fn a_0_19_report_with_no_timing_data_is_not_taken_for_a_0_18_report() {
    let mut json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(fixture_path("report-0.19.0.json")).unwrap())
            .unwrap();
    json["raw_metrics"]["requests"] = serde_json::json!({});
    json["raw_metrics"]["transactions"] = serde_json::json!([]);
    json["raw_metrics"]["scenarios"] = serde_json::json!([]);
    for table in [
        "raw_request_metrics",
        "raw_response_metrics",
        "transaction_metrics",
        "scenario_metrics",
        "status_code_metrics",
    ] {
        json[table] = serde_json::json!([]);
    }
    let text = json.to_string();
    assert!(!text.contains("times_us"), "{}", text);
    let loaded = LoadedReport::parse(&text).expect("a 0.19 report with no timing data is read");
    assert!(loaded.data.raw_request_metrics.is_empty());
    assert_eq!(loaded.record.goose_version, "0.19.0");

    json.as_object_mut().unwrap().remove("goose_version");
    match LoadedReport::parse(&json.to_string()) {
        Err(error) => assert_eq!(error.describe(|e| e.to_string()), GOOSE_0_18_REPORT),
        Ok(_) => panic!("a report without goose_version was read"),
    }
}

#[test]
fn a_report_with_microseconds_round_trips_as_a_baseline() {
    let metrics = request_metrics(&[("GET /", &[400, 2_350, 37_999])]);
    let report = report_of(&metrics, None);
    let dir = std::env::temp_dir().join(format!("goose-us-baseline-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("report.json");
    std::fs::write(&path, report_json(&report).to_string()).unwrap();
    let baseline = load_baseline_file(&path).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    // The raw timing data keeps every microsecond bucket, and the rows are
    // rebuilt from it.
    let raw = &baseline.raw_metrics.requests["GET /"].raw_data;
    assert_eq!(raw, &metrics.requests["GET /"].raw_data);
    assert_eq!(
        baseline.raw_request_metrics[0]
            .response_time_minimum
            .to_string(),
        "0.4"
    );
}

/// A report with microseconds, loaded as a baseline, gives no delta to the
/// same times: its rows are rebuilt from its microsecond buckets, not read
/// from its rows.
#[test]
fn a_report_with_microseconds_gives_no_delta_to_the_same_times() {
    let mut metrics = request_metrics(&[("GET /", &[2_350; 5])]);
    let mut transaction = TransactionMetricAggregate::new(
        0,
        Arc::from("Scenario"),
        0,
        TransactionName::TransactionOnly(Arc::from("t")),
    );
    let mut scenario = ScenarioMetricAggregate::new(0, Arc::from("Scenario"));
    for _ in 0..5 {
        transaction.set_time_us(2_350, true);
        scenario.update_us(2_350, 0);
    }
    metrics.transactions = vec![vec![transaction]];
    metrics.scenarios = vec![scenario];
    let dir = std::env::temp_dir().join(format!("goose-us-no-delta-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("report.json");
    std::fs::write(&path, report_json(&report_of(&metrics, None)).to_string()).unwrap();
    let baseline = load_baseline_file(&path).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let report = report_of(&metrics, Some(&baseline));
    let request = &report.raw_request_metrics[0];
    assert_eq!(request.response_time_minimum.to_string(), "2.35 (+0)");
    assert_eq!(request.response_time_maximum.to_string(), "2.35 (+0)");
    assert_eq!(
        report.raw_response_metrics[0].percentile_50.to_string(),
        "2.35 (+0)"
    );
    let transactions = report.transaction_metrics.unwrap();
    let transaction = transactions.iter().find(|row| row.name == "t").unwrap();
    assert_eq!(transaction.response_time_minimum.to_string(), "2.35 (+0)");
    assert_eq!(transaction.response_time_maximum.to_string(), "2.35 (+0)");
    let scenario = &report.scenario_metrics.unwrap()[0];
    assert_eq!(scenario.response_time_minimum.to_string(), "2.35 (+0)");
    assert_eq!(scenario.response_time_maximum.to_string(), "2.35 (+0)");
}

/// A report with microseconds and coordinated omission adjusted rows, loaded
/// as a baseline, gives no delta to the same adjusted times: those rows are
/// rebuilt from the microsecond buckets too.
#[test]
fn a_report_with_microseconds_gives_no_coordinated_omission_delta_to_the_same_times() {
    let mut metrics = request_metrics(&[("GET /", &[2_350; 5])]);
    let mut adjusted = GooseRequestMetricTimingData::default();
    for _ in 0..5 {
        adjusted.record_time_us(2_350);
    }
    metrics
        .requests
        .get_mut("GET /")
        .unwrap()
        .coordinated_omission_data = Some(adjusted);
    let dir = std::env::temp_dir().join(format!("goose-us-co-no-delta-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("report.json");
    std::fs::write(&path, report_json(&report_of(&metrics, None)).to_string()).unwrap();
    let baseline = load_baseline_file(&path).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let report = report_of(&metrics, Some(&baseline));
    let co_request = &report.co_request_metrics.as_ref().unwrap()[0];
    assert_eq!(co_request.name, "/");
    assert_eq!(co_request.response_time_maximum.to_string(), "2.35 (+0)");
    let co_response = &report.co_response_metrics.as_ref().unwrap()[0];
    assert_eq!(co_response.name, "/");
    assert_eq!(co_response.percentile_50.to_string(), "2.35 (+0)");
}

/// A report with microseconds from a run with transactions but no requests,
/// loaded as a baseline, gives no delta to the same transaction and scenario
/// times: its rows are rebuilt too.
#[test]
fn a_report_with_microseconds_and_no_requests_gives_no_delta_to_the_same_times() {
    let mut metrics = GooseMetrics {
        duration: 60,
        ..Default::default()
    };
    let mut transaction = TransactionMetricAggregate::new(
        0,
        Arc::from("Scenario"),
        0,
        TransactionName::TransactionOnly(Arc::from("t")),
    );
    transaction.set_time_us(140, true);
    let mut scenario = ScenarioMetricAggregate::new(0, Arc::from("Scenario"));
    scenario.update_us(140, 0);
    metrics.transactions = vec![vec![transaction]];
    metrics.scenarios = vec![scenario];
    let dir = std::env::temp_dir().join(format!("goose-us-no-requests-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("report.json");
    std::fs::write(&path, report_json(&report_of(&metrics, None)).to_string()).unwrap();
    let baseline = load_baseline_file(&path).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let report = report_of(&metrics, Some(&baseline));
    let transactions = report.transaction_metrics.unwrap();
    let transaction = transactions.iter().find(|row| row.name == "t").unwrap();
    assert_eq!(transaction.response_time_minimum.to_string(), "0.14 (+0)");
    let scenario = &report.scenario_metrics.unwrap()[0];
    assert_eq!(scenario.response_time_maximum.to_string(), "0.14 (+0)");
}

/// A report with microseconds whose request key does not start with its
/// method is refused, not rebuilt.
#[test]
fn a_report_with_microseconds_and_a_key_without_its_method_is_refused() {
    let metrics = request_metrics(&[("GET /", &[2_350; 5])]);
    let mut json = report_json(&report_of(&metrics, None));
    let requests = json["raw_metrics"]["requests"].as_object_mut().unwrap();
    let request = requests.remove("GET /").unwrap();
    requests.insert("/".to_string(), request);
    let dir = std::env::temp_dir().join(format!("goose-us-bad-key-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("report.json");
    std::fs::write(&path, json.to_string()).unwrap();
    let loaded = load_baseline_file(&path);
    std::fs::remove_dir_all(&dir).unwrap();
    let error = format!("{:?}", loaded.expect_err("refused"));
    assert!(
        error.contains("does not start with its method"),
        "{}",
        error
    );
}

#[test]
fn transaction_and_scenario_minimums_under_a_millisecond() {
    let mut metrics = GooseMetrics::default();
    let mut fast = TransactionMetricAggregate::new(
        0,
        Arc::from("Scenario"),
        0,
        TransactionName::TransactionOnly(Arc::from("fast")),
    );
    for us in [400, 450, 500] {
        fast.set_time_us(us, true);
    }
    assert_eq!(fast.run_times.minimum_time_us, 400);
    let mut instant = TransactionMetricAggregate::new(
        0,
        Arc::from("Scenario"),
        1,
        TransactionName::TransactionOnly(Arc::from("instant")),
    );
    // A time of 0 is a real minimum, not an unset one.
    instant.set_time_us(0, true);
    instant.set_time_us(5_000, true);
    assert_eq!(instant.run_times.minimum_time_us, 0);
    metrics.transactions = vec![vec![fast, instant]];

    let mut scenario = ScenarioMetricAggregate::new(0, Arc::from("Scenario"));
    scenario.update_us(700, 0);
    scenario.update_us(900, 1);
    assert_eq!(scenario.run_times.minimum_time_us, 700);
    let mut zero = ScenarioMetricAggregate::new(1, Arc::from("Zero"));
    zero.update_us(0, 0);
    zero.update_us(3_000, 0);
    assert_eq!(zero.run_times.minimum_time_us, 0);
    metrics.scenarios = vec![scenario, zero];

    let report = report_of(&metrics, None);
    let transactions = report.transaction_metrics.unwrap();
    let minimum = |name: &str| {
        transactions
            .iter()
            .find(|row| row.name == name && !row.is_scenario)
            .unwrap()
            .response_time_minimum
            .to_string()
    };
    assert_eq!(minimum("fast"), "0.4");
    assert_eq!(minimum("instant"), "0");
    assert_eq!(minimum("Aggregated"), "0");
    let scenarios = report.scenario_metrics.unwrap();
    assert_eq!(scenarios[0].response_time_minimum.to_string(), "0.7");
    assert_eq!(scenarios[1].response_time_minimum.to_string(), "0");
    assert_eq!(scenarios[2].name, "Aggregated");
    assert_eq!(scenarios[2].response_time_minimum.to_string(), "0");
}

#[test]
fn sub_millisecond_transaction_without_a_zero_reports_its_minimum() {
    let mut metrics = GooseMetrics::default();
    let mut only = TransactionMetricAggregate::new(
        0,
        Arc::from("Scenario"),
        0,
        TransactionName::TransactionOnly(Arc::from("only")),
    );
    only.set_time_us(250, true);
    only.set_time_us(600, true);
    metrics.transactions = vec![vec![only]];
    let report = report_of(&metrics, None);
    let transactions = report.transaction_metrics.unwrap();
    let aggregated = transactions.last().unwrap();
    assert_eq!(aggregated.name, "Aggregated");
    // Not 1, and not 0.
    assert_eq!(aggregated.response_time_minimum.to_string(), "0.25");
}

fn get_request() -> GooseRequestMetric {
    GooseRequestMetric::new(
        GooseRawRequest::new(GooseMethod::Get, "/", vec![], ""),
        TransactionDetail {
            scenario_index: 0,
            scenario_name: Arc::from("Scenario"),
            transaction_index: None,
            transaction_name: TransactionName::TransactionOnly(Arc::from("")),
        },
        "/",
        0,
        0,
    )
}

#[test]
fn request_and_transaction_metrics_carry_their_microseconds() {
    let mut request = get_request();
    request.set_response_duration(Duration::from_micros(2_345));
    assert_eq!(request.response_time, 2);
    assert_eq!(request.response_time_fraction_us, 345);
    assert_eq!(request.response_time_micros(), 2_345);
    // An old log line without the fraction reads as whole milliseconds.
    let mut json = serde_json::to_value(&request).unwrap();
    json.as_object_mut()
        .unwrap()
        .remove("response_time_fraction_us");
    let old: GooseRequestMetric = serde_json::from_value(json).unwrap();
    assert_eq!(old.response_time_micros(), 2_000);

    let mut transaction = TransactionMetric::new(0, 0, 0, Arc::from("t"), 0);
    transaction.set_duration(Duration::from_micros(1_250), true);
    assert_eq!(transaction.run_time, 1);
    assert_eq!(transaction.run_time_fraction_us, 250);
    assert_eq!(transaction.run_time_micros(), 1_250);
}

/// `Debug`, the raw request log's format, is written by hand to leave out the
/// private fractions, so a field added later must be added there too.
#[test]
fn raw_request_log_lists_every_serialized_field() {
    let request = get_request();
    // Pretty printed, the struct's own fields are the lines indented once, so a
    // field of `raw` with the same name does not stand in for a missing one.
    let raw = format!("{request:#?}");
    let json = serde_json::to_value(&request).unwrap();
    for key in json.as_object().unwrap().keys() {
        assert!(raw.contains(&format!("\n    {key}: ")), "{} missing", key);
    }
}

/// A user whose request metrics arrive on the returned channel.
fn user_with_channel() -> (GooseUser, flume::Receiver<GooseMetric>) {
    let configuration = crate::config::GooseConfiguration::parse_args_default(&[] as &[&str])
        .expect("default configuration");
    let mut user =
        GooseUser::single("http://localhost:8080".parse().unwrap(), &configuration).unwrap();
    let (tx, rx) = flume::unbounded();
    user.metrics_channel = Some(tx);
    (user, rx)
}

fn received_request(rx: &flume::Receiver<GooseMetric>) -> GooseRequestMetric {
    match rx.try_recv().expect("a request metric") {
        GooseMetric::Request(request) => *request,
        other => panic!("expected a request metric, got {:?}", other),
    }
}

#[tokio::test]
async fn custom_requests_land_with_their_microseconds() {
    let (mut user, rx) = user_with_channel();
    user.record_custom_request_duration(
        "UDP",
        "ping",
        Duration::from_micros(400),
        true,
        None,
        None,
    )
    .await
    .unwrap();
    user.flush_pending_request().unwrap();
    let ping = received_request(&rx);
    assert_eq!(ping.response_time, 0);
    assert_eq!(ping.response_time_micros(), 400);

    user.record_custom_request("TCP", "send", 3, true, None, None)
        .await
        .unwrap();
    user.flush_pending_request().unwrap();
    let send = received_request(&rx);
    assert_eq!(send.response_time, 3);
    assert_eq!(send.response_time_micros(), 3_000);

    // Both land in their buckets.
    let mut aggregate = GooseRequestMetricAggregate::new("ping", GooseMethod::Custom, 0, "UDP");
    aggregate.record_time_us(ping.response_time_micros(), false);
    aggregate.record_time_us(send.response_time_micros(), false);
    assert_eq!(aggregate.raw_data.minimum_time_us, 400);
    assert_eq!(aggregate.raw_data.maximum_time_us, 3_000);
}

fn snapshot_input(metrics: &GooseMetrics) -> DashboardSnapshotInput<'_> {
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

#[test]
fn dashboard_snapshot_carries_microseconds() {
    let mut metrics = request_metrics(&[("GET /", &[40, 400, 400, 900])]);
    metrics.duration = 10;
    let snap = build_dashboard_snapshot(snapshot_input(&metrics));
    let us = snap
        .aggregate
        .response_time_us
        .as_ref()
        .expect("microseconds");
    assert_eq!((us.min, us.max), (40, 900));
    assert!(within_one_percent(us.p50, 400), "{}", us.p50);
    assert!(within_one_percent(us.p99, 900), "{}", us.p99);
    // The whole milliseconds beside them are truncated from them.
    assert_eq!(snap.aggregate.response_time_min_ms, 0);
    assert_eq!(snap.aggregate.percentile_ms.p50, 0);
    assert!((snap.aggregate.response_time_avg_ms - 0.435).abs() < 1e-9);
    let row = &snap.requests[0];
    let row_us = row.response_time_us.as_ref().expect("row microseconds");
    assert_eq!((row_us.min, row_us.max), (40, 900));

    // A transaction and a scenario row of 400 µs.
    let mut transaction = TransactionMetricAggregate::new(
        0,
        Arc::from("Scenario"),
        0,
        TransactionName::TransactionOnly(Arc::from("t")),
    );
    transaction.set_time_us(400, true);
    let mut scenario = ScenarioMetricAggregate::new(0, Arc::from("Scenario"));
    scenario.update_us(400, 0);
    metrics.transactions = vec![vec![transaction]];
    metrics.scenarios = vec![scenario];
    let snap = build_dashboard_snapshot(snapshot_input(&metrics));
    for us in [
        &snap.transactions[0].response_time_us,
        &snap.scenarios[0].response_time_us,
    ] {
        assert_eq!(
            (us.min, us.max, us.p50, us.p95, us.p99),
            (400, 400, 400, 400, 400)
        );
    }

    // Coordinated omission adjusted figures too.
    let mut metrics = GooseMetrics {
        coordinated_omission_metrics: Some(CoordinatedOmissionMetrics::new(
            GooseCoordinatedOmissionMitigation::Average,
        )),
        ..Default::default()
    };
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
    let mut a = GooseRequestMetricAggregate::new("/a", GooseMethod::Get, 0, "");
    a.success_count = 20;
    for _ in 0..20 {
        a.record_time_us(400, false);
    }
    a.record_time(5, true);
    metrics.requests.insert("GET /a".to_string(), a);
    let snap = build_dashboard_snapshot(snapshot_input(&metrics));
    let co = snap.aggregate.co_adjusted.as_ref().expect("adjusted");
    let co_us = co.response_time_us.as_ref().expect("adjusted microseconds");
    assert_eq!((co_us.min, co_us.max), (400, 5_000));
    let row_co = snap.requests[0].co_adjusted.as_ref().unwrap();
    assert_eq!(row_co.response_time_us.as_ref().unwrap().max, 5_000);
}

/// Metrics holding one request aggregate per `(key, times)`, its times in
/// microseconds, all successful.
fn request_metrics(requests: &[(&str, &[u64])]) -> GooseMetrics {
    let mut metrics = GooseMetrics {
        duration: 60,
        ..Default::default()
    };
    for (key, times) in requests {
        let (method, path) = key.split_once(' ').unwrap();
        assert_eq!(method, "GET");
        let mut aggregate = GooseRequestMetricAggregate::new(path, GooseMethod::Get, 0, "");
        for &us in times.iter() {
            aggregate.record_time_us(us, false);
        }
        aggregate.success_count = times.len();
        metrics.requests.insert(key.to_string(), aggregate);
    }
    metrics
}

fn report_of<'m>(metrics: &'m GooseMetrics, baseline: Option<&ReportData>) -> ReportData<'m> {
    prepare_data_with_baseline(
        ReportOptions {
            no_transaction_metrics: false,
            no_scenario_metrics: false,
            no_status_codes: false,
        },
        metrics,
        baseline,
    )
}

/// The cells of `key`'s row in the console's response time table: name,
/// average, minimum, maximum and median.
fn console_response_time_cells(metrics: &GooseMetrics, key: &str) -> Vec<String> {
    let text = metrics.to_string();
    let table = text
        .split("Avg (ms)")
        .nth(1)
        .expect("a response time table");
    let line = table
        .lines()
        .find(|line| line.trim_start().starts_with(key))
        .expect("the request's row");
    line.split('|')
        .map(|cell| cell.trim().to_string())
        .collect()
}

/// The slowest time is the 100th percentile, and the fastest the rank 1
/// percentile, even past the counts an `f32` holds exactly: 29,416,273
/// times, which an `f32` rounds to 29,416,272, put the 100th percentile one
/// time short of the slowest.
#[test]
fn percentiles_rank_every_time_past_f32_precision() {
    let total = 29_416_273;
    let buckets = [(bucket_value(1_680), total - 1), (bucket_value(1_700), 1)];
    let maximum = super::buckets::percentile(buckets, total, 1_680, 1_700, 1.0);
    assert_eq!(maximum, 1_700, "the 100th percentile is the slowest time");

    let mut timing = GooseRequestMetricTimingData::new(None);
    timing.record_time_us(1_680);
    timing.record_time_us(1_700);
    timing
        .times_us
        .insert(super::buckets::bucket_floor(1_680), total - 1);
    timing.counter = total;
    assert_eq!(timing.percentile_us(1.0), 1_700);
}

/// An average and a standard deviation are times, shown as times are, in
/// the HTML and Markdown reports: a mean of 1.5 ms reads 1.5, not 1.50.
#[test]
fn html_and_markdown_reports_show_averages_as_times() {
    let mut metrics = request_metrics(&[("GET /", &[1_000, 2_000])]);
    let mut adjusted = GooseRequestMetricTimingData::default();
    adjusted.record_time_us(1_000);
    adjusted.record_time_us(2_000);
    metrics
        .requests
        .get_mut("GET /")
        .unwrap()
        .coordinated_omission_data = Some(adjusted);
    let mut transaction = TransactionMetricAggregate::new(
        0,
        Arc::from("Scenario"),
        0,
        TransactionName::TransactionOnly(Arc::from("t")),
    );
    let mut scenario = ScenarioMetricAggregate::new(0, Arc::from("Scenario"));
    for us in [1_000, 2_000] {
        transaction.set_time_us(us, true);
        scenario.update_us(us, 0);
    }
    metrics.transactions = vec![vec![transaction]];
    metrics.scenarios = vec![scenario];
    let report = report_of(&metrics, None);

    let html = crate::report::raw_request_metrics_row(report.raw_request_metrics[0].clone());
    assert!(html.contains("<td>1.5</td>"), "{}", html);
    let transactions = report.transaction_metrics.clone().unwrap();
    let row = transactions.iter().find(|row| row.name == "t").unwrap();
    let html = crate::report::transaction_metrics_row(row.clone());
    assert!(html.contains("<td>1.5</td>"), "{}", html);
    let html =
        crate::report::scenario_metrics_row(report.scenario_metrics.clone().unwrap()[0].clone());
    assert!(html.contains("<td>1.5</td>"), "{}", html);
    let html = crate::report::coordinated_omission_request_metrics_row(
        report.co_request_metrics.clone().unwrap()[0].clone(),
    );
    assert!(html.contains("<td>1.5</td>"), "{}", html);
    // The standard deviation of the measured and adjusted averages, 0.
    assert!(html.contains("<td>0</td>"), "{}", html);

    let mut markdown = Vec::new();
    crate::report::write_markdown_report(&mut markdown, report, &[]).unwrap();
    let markdown = String::from_utf8(markdown).unwrap();
    assert!(
        markdown.contains("| GET | / | 2 | 0 | 1.5 | 1 | 2 |"),
        "{}",
        markdown
    );
    assert!(
        markdown.contains("| 0.0 t | 2 | 0 | 1.5 | 1 | 2 |"),
        "{}",
        markdown
    );
    assert!(
        markdown.contains("| Scenario | 1 | 2 | 1.5 | 1  | 2 |"),
        "{}",
        markdown
    );
    assert!(!markdown.contains("1.50"), "{}", markdown);
}

/// A status code breakdown's average is a time, shown as times are, in the
/// console and the HTML and Markdown reports: a mean of 1.5 ms reads 1.5.
#[test]
fn status_code_breakdown_averages_show_as_times() {
    let mut metrics = request_metrics(&[("GET /", &[1_000, 2_000, 1_000, 2_000])]);
    let request = metrics.requests.get_mut("GET /").unwrap();
    for (status, us) in [(200, 1_000), (200, 2_000), (500, 1_000), (500, 2_000)] {
        request.record_status_code_time_us(status, us);
    }
    let console = metrics.to_string();
    let breakdowns: Vec<Vec<&str>> = console
        .lines()
        .filter(|line| line.contains("\u{2514}\u{2500}"))
        .map(|line| line.split('|').map(str::trim).collect())
        .collect();
    assert_eq!(breakdowns.len(), 2, "{}", console);
    for cells in &breakdowns {
        assert_eq!(cells[1..4], ["1.5", "1", "2"], "{}", console);
    }
    let report = report_of(&metrics, None);
    let rows: Vec<_> = report
        .raw_request_metrics
        .iter()
        .filter(|row| row.is_breakdown)
        .collect();
    assert_eq!(rows.len(), 2);
    for row in rows {
        let html = crate::report::raw_request_metrics_row(row.clone());
        assert!(html.contains("<td>1.5</td>"), "{}", html);
    }
    let mut markdown = Vec::new();
    crate::report::write_markdown_report(&mut markdown, report, &[]).unwrap();
    let markdown = String::from_utf8(markdown).unwrap();
    for status in [200, 500] {
        let line = format!("| | \u{2514}\u{2500} {status} (50.0%) | 2 | | 1.5 | 1 | 2 | | |");
        assert!(markdown.contains(&line), "{}", markdown);
    }
}

/// A status code breakdown's average on a half microsecond, 4.5 µs, reads
/// the same in the console and the HTML report.
#[test]
fn a_breakdown_average_on_a_half_microsecond_reads_the_same_everywhere() {
    let mut metrics = request_metrics(&[("GET /", &[4, 5, 1_000])]);
    let request = metrics.requests.get_mut("GET /").unwrap();
    for (status, us) in [(200, 4), (200, 5), (500, 1_000)] {
        request.record_status_code_time_us(status, us);
    }
    let console = metrics.to_string();
    let line = console
        .lines()
        .find(|line| line.contains("\u{2514}\u{2500} 200"))
        .expect("the 200 breakdown");
    let cells: Vec<&str> = line.split('|').map(str::trim).collect();
    assert_eq!(cells[1], "0.01", "{}", console);
    let report = report_of(&metrics, None);
    let row = report
        .raw_request_metrics
        .iter()
        .find(|row| row.is_breakdown && row.method.starts_with("200"))
        .unwrap();
    let html = crate::report::raw_request_metrics_row(row.clone());
    assert!(html.contains("<td>0.01</td>"), "{}", html);
    // The maximum, 5 µs, also reads 0.01, so check the average cell itself.
    assert_eq!(format_value(&row.response_time_average), "0.01");
}

/// Two JSON reports with microseconds compare by their microseconds: each
/// run's rows are rebuilt from its raw timing data, as a baseline's are.
#[cfg(feature = "dashboard")]
#[test]
fn reports_with_microseconds_compare_by_their_microseconds() {
    let metrics = request_metrics(&[("GET /", &[2_350; 5])]);
    let dir = std::env::temp_dir().join(format!("goose-us-compare-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("report.json");
    std::fs::write(&path, report_json(&report_of(&metrics, None)).to_string()).unwrap();
    let markdown = super::common::compare_reports(&path, "run", &path, "baseline").unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let markdown = String::from_utf8(markdown).unwrap();
    // Average, minimum and maximum.
    assert!(
        markdown.contains("| 2.35 (+0) | 2.35 (+0) | 2.35 (+0) |"),
        "{}",
        markdown
    );
}

/// The cells of a row of the HTML report, as it shows them.
fn html_cells(row: &str) -> Vec<String> {
    row.split("<td")
        .skip(1)
        .map(|cell| {
            let text = &cell[cell.find('>').unwrap() + 1..cell.find("</td>").unwrap()];
            text.trim_end_matches("</strong>").trim().to_string()
        })
        .collect()
}

/// A JSON report row's `field` as the HTML report would show it: from the
/// microseconds beside it when the row has them, otherwise from the field
/// itself, in milliseconds; empty for `null`, as the HTML report shows it.
fn json_shown(row: &serde_json::Value, field: &str) -> String {
    if let Some(us) = row
        .get(format!("{field}_us"))
        .and_then(serde_json::Value::as_u64)
    {
        return format_micros(us, false);
    }
    match row[field].as_f64() {
        Some(ms) => format_ms(ms, false),
        None => String::new(),
    }
}

/// Requests, a transaction and a scenario timed under a millisecond, or
/// just over one: a p50 of 0.59 ms.
fn sub_millisecond_metrics() -> GooseMetrics {
    let mut metrics = request_metrics(&[
        (
            "GET /",
            &[450, 520, 560, 590, 590, 590, 590, 590, 640, 700, 820, 950],
        ),
        ("GET /about", &[380, 610, 680, 730, 1_240]),
    ]);
    let mut transaction = TransactionMetricAggregate::new(
        0,
        Arc::from("Scenario"),
        0,
        TransactionName::TransactionOnly(Arc::from("index")),
    );
    for us in [590, 640, 720] {
        transaction.set_time_us(us, true);
    }
    metrics.transactions = vec![vec![transaction]];
    let mut scenario = ScenarioMetricAggregate::new(0, Arc::from("Scenario"));
    scenario.update_us(1_230, 0);
    scenario.update_us(1_870, 1);
    metrics.scenarios = vec![scenario];
    metrics
}

/// [`sub_millisecond_metrics`], with `GET /about`'s times also taken with
/// coordinated omission mitigation: its five measured times and five
/// synthetic ones.
fn sub_millisecond_metrics_with_coordinated_omission() -> GooseMetrics {
    let mut metrics = sub_millisecond_metrics();
    let about = metrics.requests.get_mut("GET /about").unwrap();
    let mut mitigated = about.raw_data.clone();
    for us in [1_100, 1_200, 1_300, 1_400, 1_500] {
        mitigated.record_time_us(us);
    }
    about.coordinated_omission_data = Some(mitigated);
    metrics
}

/// The reports of `metrics`, written as a run writes them.
fn report_source<'a>(
    metrics: &'a GooseMetrics,
    configuration: &'a crate::GooseConfiguration,
    record: &'a crate::runs::RunRecord,
    graph_data: &'a crate::graph::GraphData,
) -> ReportSource<'a> {
    ReportSource {
        configuration,
        metrics,
        graph_data,
        graphs: true,
        heatmap: None,
        percentiles: None,
        loaded: None,
        record,
        graph_data_in_json: false,
    }
}

/// The JSON report, written as a run writes it, holds every time the HTML
/// report of the same run shows, at the HTML report's precision: a p50 of
/// 0.59 ms is 0.59 in both, not 0 in the JSON report.
#[test]
fn json_report_times_agree_with_the_html_report_under_a_millisecond() {
    let metrics = sub_millisecond_metrics();

    let configuration = crate::GooseConfiguration::default();
    let record = crate::runs::RunRecord::default();
    let graph_data = crate::graph::GraphData::new();
    let source = report_source(&metrics, &configuration, &record, &graph_data);
    let html = source.html(None).unwrap();
    let mut json = Vec::new();
    source.write_json(&mut json, None).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&json).unwrap();
    let data = source.data(None);

    let mut disagree = Vec::new();
    let mut compare = |table: &str, html_rows: Vec<String>, fields: &[(&str, usize)]| {
        let json_rows: Vec<&serde_json::Value> = json[table]
            .as_array()
            .unwrap_or_else(|| panic!("{}", table))
            .iter()
            .filter(|row| row["is_scenario"] != true)
            .collect();
        assert_eq!(json_rows.len(), html_rows.len(), "{table}");
        for (json_row, html_row) in json_rows.into_iter().zip(&html_rows) {
            assert!(html.contains(html_row.as_str()), "{}: {}", table, html_row);
            let cells = html_cells(html_row);
            for &(field, cell) in fields {
                let shown = json_shown(json_row, field);
                if shown != cells[cell] {
                    disagree.push(format!(
                        "{table} {} {field}: JSON {shown} ms, HTML {} ms",
                        json_row["name"], cells[cell]
                    ));
                }
            }
        }
    };
    compare(
        "raw_request_metrics",
        data.raw_request_metrics
            .iter()
            .filter(|row| !row.is_breakdown)
            .cloned()
            .map(crate::report::raw_request_metrics_row)
            .collect(),
        &[
            ("response_time_average", 4),
            ("response_time_minimum", 5),
            ("response_time_maximum", 6),
        ],
    );
    compare(
        "raw_response_metrics",
        data.raw_response_metrics
            .iter()
            .cloned()
            .map(crate::report::response_metrics_row)
            .collect(),
        &[
            ("percentile_50", 2),
            ("percentile_60", 3),
            ("percentile_70", 4),
            ("percentile_80", 5),
            ("percentile_90", 6),
            ("percentile_95", 7),
            ("percentile_99", 8),
            ("percentile_100", 9),
        ],
    );
    compare(
        "transaction_metrics",
        data.transaction_metrics
            .as_ref()
            .unwrap()
            .iter()
            .filter(|row| !row.is_scenario)
            .cloned()
            .map(crate::report::transaction_metrics_row)
            .collect(),
        &[
            ("response_time_average", 3),
            ("response_time_minimum", 4),
            ("response_time_maximum", 5),
        ],
    );
    compare(
        "scenario_metrics",
        data.scenario_metrics
            .as_ref()
            .unwrap()
            .iter()
            .cloned()
            .map(crate::report::scenario_metrics_row)
            .collect(),
        &[
            ("response_time_average", 3),
            ("response_time_minimum", 4),
            ("response_time_maximum", 5),
        ],
    );
    assert!(
        disagree.is_empty(),
        "the JSON report disagrees with the HTML report:\n{}",
        disagree.join("\n")
    );
}

/// Each time `fields` names in a JSON report row: in whole milliseconds
/// under its own name when `ms` is set, absent from the row otherwise, and
/// in microseconds under its name with `_us` added when `us` is set, absent
/// otherwise.
fn assert_time_fields(row: &serde_json::Value, fields: &[&str], ms: bool, us: bool) {
    for field in fields {
        let field_us = format!("{field}_us");
        for (name, written) in [(field.to_string(), ms), (field_us, us)] {
            match row.get(&name) {
                Some(value) => assert!(written && value.is_u64(), "{}: {}", name, row),
                None => assert!(!written, "{} is missing: {}", name, row),
            }
        }
    }
}

/// The time fields of each table's rows.
const REQUEST_TIMES: &[&str] = &["response_time_minimum", "response_time_maximum"];
const RESPONSE_TIMES: &[&str] = &[
    "percentile_50",
    "percentile_60",
    "percentile_70",
    "percentile_80",
    "percentile_90",
    "percentile_95",
    "percentile_99",
    "percentile_100",
];

/// Each time in every row of a JSON report, by the rule of
/// `assert_time_fields`.
fn assert_report_time_fields(report: &serde_json::Value, ms: bool, us: bool) {
    for (table, fields) in [
        ("raw_request_metrics", REQUEST_TIMES),
        ("raw_response_metrics", RESPONSE_TIMES),
        ("transaction_metrics", REQUEST_TIMES),
        ("scenario_metrics", REQUEST_TIMES),
    ] {
        let rows = report[table].as_array().unwrap();
        assert!(!rows.is_empty(), "{}", table);
        for row in rows {
            assert_time_fields(row, fields, ms, us);
        }
    }
}

/// The JSON report `fixture`, written from `sub_millisecond_metrics` by
/// Goose `version` through its own `ReportSource::write_json`, with its
/// times written as `ms` and `us` say. It loads as a baseline and renders,
/// its rows rebuilt from its microsecond buckets whatever its rows hold, and
/// gives no delta to the same times.
fn assert_fixture_loads(fixture: &str, version: &str, ms: bool, us: bool) {
    let path = fixture_path(fixture);
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(json["goose_version"], version);
    assert_report_time_fields(&json, ms, us);
    let aggregated = json["raw_response_metrics"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(aggregated["name"], "Aggregated");
    if ms {
        // Whole milliseconds, truncated: a 0.59 ms p50 is 0.
        assert_eq!(aggregated["percentile_50"], 0);
    }
    if us {
        let p50 = aggregated["percentile_50_us"].as_u64().unwrap();
        assert!(within_one_percent(p50, 590), "{}", p50);
    }

    let metrics = sub_millisecond_metrics();
    let baseline = load_baseline_file(&path)
        .unwrap_or_else(|e| panic!("{} loads as a baseline: {:?}", fixture, e));
    let report = report_of(&metrics, Some(&baseline));
    let aggregated = report.raw_response_metrics.last().unwrap();
    assert_eq!(aggregated.percentile_50.to_string(), "0.59 (+0)");
    assert_eq!(aggregated.percentile_100.to_string(), "1.24 (+0)");
    let aggregated = report.raw_request_metrics.last().unwrap();
    assert_eq!(aggregated.response_time_minimum.to_string(), "0.38 (+0)");
    let transactions = report.transaction_metrics.unwrap();
    let index = transactions.iter().find(|row| row.name == "index").unwrap();
    assert_eq!(index.response_time_minimum.to_string(), "0.59 (+0)");
    assert_eq!(index.response_time_maximum.to_string(), "0.72 (+0)");
    let scenario = &report.scenario_metrics.unwrap()[0];
    assert_eq!(scenario.response_time_minimum.to_string(), "1.23 (+0)");
    assert_eq!(scenario.response_time_maximum.to_string(), "1.87 (+0)");

    let loaded = LoadedReport::read(std::path::Path::new(&path))
        .unwrap_or_else(|e| panic!("{} renders: {}", fixture, e));
    let aggregated = loaded.data.raw_response_metrics.last().unwrap();
    assert_eq!(aggregated.percentile_50.to_string(), "0.59");
    let aggregated = loaded.data.raw_request_metrics.last().unwrap();
    assert_eq!(aggregated.response_time_minimum.to_string(), "0.38");
}

/// A JSON report written by Goose 0.19.0: its rows hold only whole
/// milliseconds, a 0.59 ms p50 as 0.
#[test]
fn a_0_19_0_report_loads_as_a_baseline_with_its_microseconds() {
    assert_fixture_loads("report-0.19.0.json", "0.19.0", true, false);
}

/// A JSON report written by Goose 0.19.1 (release-0.19, `0.19.1-dev`): its
/// rows hold each time twice, in whole milliseconds and in microseconds.
#[test]
fn a_0_19_1_report_loads_as_a_baseline_with_its_microseconds() {
    assert_fixture_loads("report-0.19.1.json", "0.19.1-dev", true, true);
}

/// A JSON report written by Goose 0.20 (`0.20.0-dev`): its rows hold each
/// time once, in microseconds.
#[test]
fn a_0_20_report_loads_as_a_baseline_with_its_microseconds() {
    assert_fixture_loads("report-0.20.json", "0.20.0-dev", false, true);
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(fixture_path("report-0.20.json")).unwrap())
            .unwrap();
    for (table, field) in [
        ("raw_request_metrics", "response_time_average_us"),
        ("transaction_metrics", "response_time_average_us"),
        ("scenario_metrics", "response_time_average_us"),
    ] {
        for row in json[table].as_array().unwrap() {
            assert!(row.get("response_time_average").is_none(), "{}", row);
            let heading = row["is_scenario"] == true;
            assert!(
                row[field].is_u64() || (heading && row[field].is_null()),
                "{}",
                row
            );
        }
    }
    for request in json["raw_metrics"]["requests"]
        .as_object()
        .unwrap()
        .values()
    {
        for field in ["times", "minimum_time", "maximum_time", "total_time"] {
            assert!(request["raw_data"].get(field).is_none(), "{}", request);
        }
    }
}

/// A JSON report from this build writes every time once, in microseconds,
/// under its `_us` name, and never under the old millisecond name; it loads
/// as a baseline. Goose 0.19.x
/// cannot load it as a baseline, as its rows lack the whole millisecond
/// fields 0.19.x requires.
#[test]
fn a_report_writes_microsecond_rows_only_and_loads_as_a_baseline() {
    let metrics = sub_millisecond_metrics();
    let configuration = crate::GooseConfiguration::default();
    let record = crate::runs::RunRecord::default();
    let graph_data = crate::graph::GraphData::new();
    let source = report_source(&metrics, &configuration, &record, &graph_data);
    let mut json = Vec::new();
    source.write_json(&mut json, None).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_report_time_fields(&report, false, true);
    for row in report["raw_request_metrics"].as_array().unwrap() {
        assert!(row.get("is_breakdown").is_none(), "{}", row);
    }
    let aggregated = report["raw_response_metrics"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    let p50 = aggregated["percentile_50_us"].as_u64().unwrap();
    assert!(within_one_percent(p50, 590), "{}", p50);

    let dir = std::env::temp_dir().join(format!("goose-us-rows-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("report.json");
    std::fs::write(&path, &json).unwrap();
    let baseline = load_baseline_file(&path);
    std::fs::remove_dir_all(&dir).unwrap();
    let baseline = baseline.expect("the report loads as a baseline");
    let report = report_of(&metrics, Some(&baseline));
    let aggregated = report.raw_response_metrics.last().unwrap();
    assert_eq!(aggregated.percentile_50.to_string(), "0.59 (+0)");
}

/// Writes the JSON report of `sub_millisecond_metrics` to `$FIXTURE`, as
/// each fixture `assert_fixture_loads` reads was written by its release:
/// `FIXTURE=... cargo test --lib write_fixture -- --ignored`.
#[test]
#[ignore]
fn write_fixture() {
    let metrics = sub_millisecond_metrics();
    let configuration = crate::GooseConfiguration::default();
    let record = crate::runs::RunRecord {
        goose_version: env!("CARGO_PKG_VERSION").to_string(),
        test: "fixture".to_string(),
        ..Default::default()
    };
    let graph_data = crate::graph::GraphData::new();
    let source = report_source(&metrics, &configuration, &record, &graph_data);
    let mut json = Vec::new();
    source.write_json(&mut json, None).unwrap();
    std::fs::write(std::env::var("FIXTURE").unwrap(), json).unwrap();
}

/// The coordinated omission rows write their microseconds, and only those:
/// the maximum, the average and the standard deviation.
#[test]
fn coordinated_omission_rows_write_their_microseconds() {
    let row = crate::report::CORequestMetric {
        method: "GET".to_string(),
        name: "/".to_string(),
        response_time_average: 0.59f64.into(),
        response_time_average_us: 590,
        response_time_standard_deviation: 0.02f64.into(),
        response_time_standard_deviation_us: 21,
        response_time_maximum: Millis(590).into(),
    };
    let json = serde_json::to_value(&row).unwrap();
    for name in [
        "response_time_maximum",
        "response_time_average",
        "response_time_standard_deviation",
    ] {
        assert!(json.get(name).is_none(), "{}: {}", name, json);
    }
    assert_eq!(json["response_time_maximum_us"], 590);
    assert_eq!(json["response_time_average_us"], 590);
    assert_eq!(json["response_time_standard_deviation_us"], 21);
}
