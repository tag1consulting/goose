//! The dashboard's whole run view of its line charts: requests and failures
//! per second, users and the average response time over the whole run, in
//! at most [`WHOLE_RUN_POINTS`] points each, folded as the heatmap's whole
//! run columns are.
//!
//! Every run folds each second into one [`WholeRunLines`] once, after the
//! second is [`GRAPH_KEEP_SECS`] old (10 minutes): a dashboard only run as
//! it prunes the second, a run that keeps its graph data whole (a report
//! will be written) when the next whole run answer is built, the second
//! staying in its graph data. A second younger than that can still change,
//! as a slow request is counted in the second it started, so an answer
//! folds those seconds into a copy of the lines, never into the lines. An
//! answer so costs the seconds that aged past the 10 minutes since the one
//! before it, plus the 10 minutes, times the request names, however long
//! the run; only the first answer on a run that keeps its graph data whole
//! folds every second older than 10 minutes, once. A request counted more
//! than 10 minutes after the second it started in misses the lines once
//! the window or an answer has folded that second, as a dashboard only run
//! has pruned it by then; the report's graphs still count it.

use super::{GraphData, MovingAverage, TimeSeries, TimeSeriesValue};
use crate::metrics::dashboard_snapshot::{WholeRunLines as WholeRunLinesBody, GRAPH_KEEP_SECS};

/// Most points a whole run line keeps, as many as the heatmap's all
/// requests columns.
pub(crate) const WHOLE_RUN_POINTS: usize = super::ALL_REQUESTS_COLUMNS;

/// A value two adjacent points of a whole run line fold into one.
pub(crate) trait Fold: Clone + Default {
    /// Fold in `later`, the value of the same or a later span.
    fn fold(&mut self, later: &Self);
}

/// A count, such as requests: summed.
impl Fold for u64 {
    fn fold(&mut self, later: &u64) {
        *self = self.saturating_add(*later);
    }
}

/// A mean weighted by request count, as the total and the count it is the
/// mean of: two fold into the mean of all their requests.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Weighted {
    total: f64,
    count: u64,
}

impl Weighted {
    /// The mean of `count` values whose mean is `mean`.
    pub(crate) fn of(mean: f64, count: u64) -> Self {
        Weighted {
            total: mean * count as f64,
            count,
        }
    }

    /// The mean, 0 without values.
    pub(crate) fn mean(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.total / self.count as f64
        }
    }
}

impl Fold for Weighted {
    fn fold(&mut self, later: &Weighted) {
        self.total += later.total;
        self.count = self.count.saturating_add(later.count);
    }
}

/// A level, such as users: the users series holds the count at the end of
/// each second, so a span's level is its last second's.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Level(pub(crate) Option<u64>);

impl Fold for Level {
    fn fold(&mut self, later: &Level) {
        if later.0.is_some() {
            *self = *later;
        }
    }
}

/// One series over the whole run in at most [`WHOLE_RUN_POINTS`] points,
/// point `i` holding seconds `i * width` to `(i + 1) * width - 1` from the
/// start. When a second past the last point arrives, adjacent pairs fold
/// into one and the width doubles, so memory stops growing however long the
/// run.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WholeRun<T> {
    width: usize,
    points: Vec<T>,
}

impl<T: Fold> Default for WholeRun<T> {
    fn default() -> Self {
        WholeRun {
            width: 1,
            points: Vec::new(),
        }
    }
}

impl<T: Fold> WholeRun<T> {
    /// Fold `value`, the value of `second`, into its point.
    pub(crate) fn add(&mut self, second: usize, value: &T) {
        while second / self.width >= WHOLE_RUN_POINTS {
            if !self.double() {
                return;
            }
        }
        let at = second / self.width;
        if self.points.len() <= at {
            self.points.resize_with(at + 1, T::default);
        }
        self.points[at].fold(value);
    }

    /// Fold adjacent pairs into one point twice as wide; false when the
    /// width cannot double.
    fn double(&mut self) -> bool {
        let Some(width) = self.width.checked_mul(2) else {
            return false;
        };
        self.width = width;
        let mut pairs = std::mem::take(&mut self.points).into_iter();
        while let Some(mut first) = pairs.next() {
            if let Some(second) = pairs.next() {
                first.fold(&second);
            }
            self.points.push(first);
        }
        true
    }

    /// Double the width until it is at least `width`.
    fn widen_to(&mut self, width: usize) {
        while self.width < width && self.double() {}
    }

    /// Seconds in each point (unit tests).
    #[cfg(test)]
    pub(crate) fn width(&self) -> usize {
        self.width
    }

    /// The points, oldest first (unit tests).
    #[cfg(test)]
    pub(crate) fn points(&self) -> &[T] {
        &self.points
    }
}

/// The whole run lines every run folds its seconds into: requests and
/// failures summed, the average weighted by request count, users by the
/// last level of each point, and the most users of any second, which a
/// point's last level can hide.
///
/// A second is in the lines once it is at or before `folded_through`, or
/// once the window pruned it from its series; never twice.
#[derive(Clone, Debug, Default)]
pub(crate) struct WholeRunLines {
    requests: WholeRun<u64>,
    errors: WholeRun<u64>,
    average: WholeRun<Weighted>,
    users: WholeRun<Level>,
    max_users: u64,
    /// Every second up to this one is folded in, from every series.
    folded_through: Option<usize>,
    /// Samples folded in, to check the cost (unit tests).
    #[cfg(test)]
    folds: usize,
}

impl WholeRunLines {
    /// Whether `second` is folded in already.
    fn holds(&self, second: usize) -> bool {
        self.folded_through.is_some_and(|through| second <= through)
    }

    /// Whether a sample of `second` is still to fold in: false when it is
    /// folded in already. Counts the samples to fold in unit tests.
    fn takes(&mut self, second: usize) -> bool {
        let takes = !self.holds(second);
        #[cfg(test)]
        {
            self.folds += usize::from(takes);
        }
        takes
    }

    /// Fold the request count of `second`, unless it is folded in already.
    pub(super) fn add_requests(&mut self, second: usize, sample: &u32) {
        if self.takes(second) {
            self.requests.add(second, &count(sample));
        }
    }

    /// Fold the failure count of `second`, unless it is folded in already.
    pub(super) fn add_errors(&mut self, second: usize, sample: &u32) {
        if self.takes(second) {
            self.errors.add(second, &count(sample));
        }
    }

    /// Fold the average response time of `second`, unless it is folded in
    /// already.
    pub(super) fn add_average(&mut self, second: usize, sample: &MovingAverage) {
        if self.takes(second) {
            self.average.add(second, &weighted(sample));
        }
    }

    /// Fold the users level of `second`, unless it is folded in already.
    pub(super) fn add_users(&mut self, second: usize, users: usize) {
        if self.takes(second) {
            self.users.add(second, &Level(Some(users as u64)));
            self.max_users = self.max_users.max(users as u64);
        }
    }

    /// The last second folded in from every series (unit tests).
    #[cfg(test)]
    pub(crate) fn folded_through(&self) -> Option<usize> {
        self.folded_through
    }

    /// Samples folded in so far (unit tests).
    #[cfg(test)]
    pub(crate) fn folds(&self) -> usize {
        self.folds
    }
}

/// Hand each sample `series` holds from second `from` through `through` to
/// `add`, with its second.
fn each_sample<T, U>(
    series: &TimeSeries<T, U>,
    from: usize,
    through: usize,
    mut add: impl FnMut(usize, &T),
) where
    T: Clone + TimeSeriesValue<T, U>,
{
    let Some(end) = series.last_absolute_second() else {
        return;
    };
    let from = from.max(series.origin);
    let through = through.min(end);
    if from > through {
        return;
    }
    for (offset, sample) in series
        .data
        .range(from - series.origin..=through - series.origin)
        .enumerate()
    {
        add(from + offset, sample);
    }
}

/// A request count as a fold.
fn count(sample: &u32) -> u64 {
    u64::from(*sample)
}

/// An average response time as a fold, weighted by its count.
fn weighted(sample: &MovingAverage) -> Weighted {
    Weighted::of(f64::from(sample.average), u64::from(sample.count))
}

impl GraphData {
    /// After a metrics reset, which restarts the rate series: the whole
    /// run lines' requests, failures and average restart too, as the
    /// report's graphs do. Users, a level over the whole run, stay, and so
    /// does `folded_through`: it is 10 minutes before the last answer, so
    /// the new rate series hold no second at or before it, but for a
    /// request started over 10 minutes before the reset, which misses the
    /// lines as it would at any other time.
    pub(super) fn reset_whole_run_rates(&mut self) {
        let lines = &mut self.whole_run;
        lines.requests = WholeRun::default();
        lines.errors = WholeRun::default();
        lines.average = WholeRun::default();
    }

    /// Fold every second after `lines.folded_through` through `through`
    /// that the graph data holds into `lines`, and move `folded_through`
    /// to it.
    fn fold_whole_run(&self, lines: &mut WholeRunLines, through: usize) {
        let from = lines.folded_through.map_or(0, |folded| folded + 1);
        if from > through {
            return;
        }
        for series in self.requests_per_second.series.values() {
            each_sample(&series.counts, from, through, |second, sample| {
                lines.add_requests(second, sample)
            });
        }
        for series in self.errors_per_second.series.values() {
            each_sample(&series.counts, from, through, |second, sample| {
                lines.add_errors(second, sample)
            });
        }
        for series in self.average_response_time_per_second.values() {
            each_sample(series, from, through, |second, sample| {
                lines.add_average(second, sample)
            });
        }
        // Users are a level: each second holds the nearest level known, as
        // the live window's users do.
        let users = &self.users_per_second;
        if !users.data.is_empty() {
            for second in from.max(users.origin)..=through {
                lines.add_users(second, users.get_held(second));
            }
        }
        lines.folded_through = Some(through);
    }

    /// The dashboard's whole run view of its line charts, through second
    /// `last`. The seconds that left the window since the last answer are
    /// folded into the lines first, once; the seconds the window still
    /// holds, which can still change, are folded into a copy.
    pub(crate) fn whole_run_lines(&mut self, last: usize) -> WholeRunLinesBody {
        // The seconds a dashboard only run would have pruned by now.
        if let Some(through) = last.checked_sub(GRAPH_KEEP_SECS as usize) {
            let mut lines = std::mem::take(&mut self.whole_run);
            self.fold_whole_run(&mut lines, through);
            self.whole_run = lines;
        }
        let mut lines = self.whole_run.clone();
        self.fold_whole_run(&mut lines, last);
        // One width for all four, so their points line up.
        let width = [
            lines.requests.width,
            lines.errors.width,
            lines.average.width,
            lines.users.width,
        ]
        .iter()
        .copied()
        .max()
        .unwrap_or(1);
        lines.requests.widen_to(width);
        lines.errors.widen_to(width);
        lines.average.widen_to(width);
        lines.users.widen_to(width);
        let len = [
            lines.requests.points.len(),
            lines.errors.points.len(),
            lines.average.points.len(),
            lines.users.points.len(),
        ]
        .iter()
        .copied()
        .max()
        .unwrap_or(0);
        // A point's rate is over the seconds it covers: the newest point may
        // cover fewer than `width`.
        let covered = |at: usize| (last + 1).saturating_sub(at * width).clamp(1, width) as f64;
        let rate = |series: &WholeRun<u64>, at: usize| {
            series.points.get(at).copied().unwrap_or(0) as f64 / covered(at)
        };
        let mut held = 0;
        WholeRunLinesBody {
            start_second: 0,
            width: width as u64,
            end_second: last as u64,
            rps: (0..len).map(|at| rate(&lines.requests, at)).collect(),
            fps: (0..len).map(|at| rate(&lines.errors, at)).collect(),
            users: (0..len)
                .map(|at| {
                    if let Some(Level(Some(users))) = lines.users.points.get(at) {
                        held = *users;
                    }
                    held
                })
                .collect(),
            avg_latency_ms: (0..len)
                .map(|at| lines.average.points.get(at).map_or(0.0, Weighted::mean))
                .collect(),
            max_users: lines.max_users,
        }
    }

    /// The whole run lines folded so far (unit tests).
    #[cfg(test)]
    pub(crate) fn whole_run_folded_for_test(&self) -> &WholeRunLines {
        &self.whole_run
    }
}

#[cfg(test)]
mod test {
    use super::*;

    /// A run of `seconds`, its counts kept at most WHOLE_RUN_POINTS wide,
    /// adjacent pairs summed, the total never changing.
    #[test]
    fn a_fold_keeps_at_most_600_points_and_every_count() {
        for seconds in [1, 599, 600, 601, 1_200, 1_201, 86_400, 1_000_003] {
            let mut run = WholeRun::<u64>::default();
            let mut total = 0;
            for second in 0..seconds {
                let value = (second % 7) as u64;
                run.add(second, &value);
                total += value;
            }
            assert!(run.points().len() <= WHOLE_RUN_POINTS, "{}", seconds);
            assert_eq!(run.points().iter().sum::<u64>(), total, "{}", seconds);
            assert!(run.width().is_power_of_two());
            assert!(seconds <= WHOLE_RUN_POINTS * run.width(), "{}", seconds);
            assert!(seconds > WHOLE_RUN_POINTS * run.width() / 2 || run.width() == 1);
            // Each point is the sum of its seconds.
            for (at, point) in run.points().iter().enumerate() {
                let expected: u64 = (at * run.width()..((at + 1) * run.width()).min(seconds))
                    .map(|second| (second % 7) as u64)
                    .sum();
                assert_eq!(*point, expected, "{} point {}", seconds, at);
            }
        }
    }

    /// A mean folds weighted by its count, a level keeps its span's last
    /// value, and a second added out of order lands in its own point.
    #[test]
    fn means_weigh_by_count_and_levels_keep_the_last() {
        let mut average = WholeRun::<Weighted>::default();
        average.add(0, &Weighted::of(10.0, 1));
        average.add(1, &Weighted::of(40.0, 3));
        average.add(1_000, &Weighted::of(5.0, 0));
        assert_eq!(average.width(), 2);
        assert_eq!(average.points()[0].mean(), 32.5);
        assert_eq!(average.points()[0].count, 4);
        assert_eq!(average.points()[500].mean(), 0.0);

        let mut users = WholeRun::<Level>::default();
        for (second, level) in [(0, 5), (1, 9), (2, 7), (3, 2)] {
            users.add(second, &Level(Some(level)));
        }
        users.add(1_500, &Level(Some(1)));
        assert_eq!(users.width(), 4);
        assert_eq!(users.points()[0], Level(Some(2)));
        assert_eq!(users.points()[1], Level(None));
        assert_eq!(users.points()[375], Level(Some(1)));

        let mut counts = WholeRun::<u64>::default();
        counts.add(5, &2);
        counts.add(3, &1);
        counts.add(5, &4);
        assert_eq!(counts.points(), &[0, 0, 0, 1, 0, 6]);
    }

    /// Feed `graph` second `second` of a test run: two request names, one
    /// every second and one every third, failures every eleventh second,
    /// users rising, and, from second 30 on, a slow request counted in the
    /// second it started, 30 seconds earlier, as a late batch is.
    fn feed(graph: &mut GraphData, second: usize) {
        for (key, every) in [("GET /a", 1), ("GET /b", 3)] {
            if second.is_multiple_of(every) {
                graph.record_requests_per_second(key, second);
                graph.record_average_response_time_per_second(
                    key.to_string(),
                    second,
                    (second % 50) as u64,
                );
            }
        }
        if second.is_multiple_of(11) {
            graph.record_errors_per_second("GET /a", second);
        }
        if second >= 30 {
            graph.record_requests_per_second("GET /slow", second - 30);
            graph.record_average_response_time_per_second(
                "GET /slow".to_string(),
                second - 30,
                30_000,
            );
        }
        graph.record_users_per_second(second / 40, second);
    }

    /// The requests a whole run answer holds, from its rates.
    fn requests_in(lines: &WholeRunLinesBody) -> u64 {
        let width = lines.width as usize;
        lines
            .rps
            .iter()
            .enumerate()
            .map(|(at, rate)| {
                let covered = (lines.end_second as usize + 1 - at * width).min(width);
                rate * covered as f64
            })
            .sum::<f64>()
            .round() as u64
    }

    /// The whole run lines of a dashboard only run, its graph data pruned
    /// to the window as it goes, are those of the same run kept whole, at
    /// every point asked, across a metrics reset and as the lines double
    /// their width: totals and points alike, at most 600 of them, users by
    /// level, and a slow request counted in its own second even when it
    /// arrives after an answer covered that second.
    #[test]
    fn pruned_and_whole_runs_give_the_same_lines() {
        let seconds = 4_000;
        let reset = 2_500;
        let mut whole = GraphData::new();
        let mut pruned = GraphData::new();
        for second in 0..seconds {
            if second == reset {
                whole.reset_rate_series(reset);
                pruned.reset_rate_series(reset);
            }
            for graph in [&mut whole, &mut pruned] {
                feed(graph, second);
            }
            pruned.prune_to_window(GRAPH_KEEP_SECS);
            // Before and after the width doubles to 2, 4 and 8, before and
            // after the reset, and at the end.
            if [599, 600, 1_199, 1_201, 2_399, 2_401, 2_499, 2_501, 3_333].contains(&second) {
                assert_eq!(
                    whole.whole_run_lines(second),
                    pruned.whole_run_lines(second),
                    "at second {second}"
                );
            }
        }
        assert!(pruned.max_series_len_for_test() <= 605);
        let last = seconds - 1;
        let a = whole.whole_run_lines(last);
        let b = pruned.whole_run_lines(last);
        assert_eq!(a, b);
        assert_eq!(a.width, 8);
        assert_eq!(a.rps.len(), 500);
        // Every request counted since the reset, a slow one by the second it
        // started in, even just before the reset.
        let counted = |every: usize| (reset..seconds).filter(|s| s.is_multiple_of(every)).count();
        let slow = seconds - reset;
        assert_eq!(requests_in(&a) as usize, counted(1) + counted(3) + slow);
        let errors: f64 = a.fps.iter().map(|rate| rate * 8.0).sum();
        assert_eq!(errors.round() as usize, counted(11));
        assert_eq!(a.users[0], 0);
        assert_eq!(*a.users.last().unwrap(), (last / 40) as u64);
        assert_eq!(a.max_users, (last / 40) as u64);
        assert!(a
            .avg_latency_ms
            .iter()
            .all(|&ms| (0.0..=30_000.0).contains(&ms)));
    }

    /// Answers every second, answers with gaps between them and one answer
    /// at the end give the same lines, on a run kept whole and on a
    /// dashboard only run: no second counted twice or left out, every
    /// request counted, slow ones too.
    #[test]
    fn repeated_answers_match_one_at_the_end() {
        let seconds = 3_000;
        for prune in [false, true] {
            let mut every_second = GraphData::new();
            let mut with_gaps = GraphData::new();
            let mut at_the_end = GraphData::new();
            for second in 0..seconds {
                for graph in [&mut every_second, &mut with_gaps, &mut at_the_end] {
                    feed(graph, second);
                    if prune {
                        graph.prune_to_window(GRAPH_KEEP_SECS);
                    }
                }
                every_second.whole_run_lines(second);
                if second % 97 == 0 || second % 641 == 0 {
                    with_gaps.whole_run_lines(second);
                }
            }
            let last = seconds - 1;
            let end = at_the_end.whole_run_lines(last);
            assert_eq!(every_second.whole_run_lines(last), end, "{prune:?}");
            assert_eq!(with_gaps.whole_run_lines(last), end, "{prune:?}");
            // Asking again changes nothing.
            assert_eq!(at_the_end.whole_run_lines(last), end, "{prune:?}");
            let expected = seconds + seconds.div_ceil(3) + (seconds - 30);
            assert_eq!(requests_in(&end) as usize, expected, "{prune:?}");
        }
    }

    /// On a four hour run kept whole with 100 request names, the first
    /// answer folds the run once; an answer a second later folds only the
    /// second that left the window since, one sample of each series.
    #[test]
    fn an_answer_folds_only_the_seconds_since_the_last() {
        let names: Vec<String> = (0..100).map(|n| format!("GET /{n}")).collect();
        let mut graph = GraphData::new();
        let record = |graph: &mut GraphData, second: usize| {
            for name in &names {
                graph.record_requests_per_second(name, second);
                graph.record_errors_per_second(name, second);
                graph.record_average_response_time_per_second(name.clone(), second, 5);
            }
            graph.record_users_per_second(10, second);
        };
        let seconds = 14_400;
        for second in 0..seconds {
            record(&mut graph, second);
        }
        let keep = GRAPH_KEEP_SECS as usize;
        graph.whole_run_lines(seconds - 1);
        let folded = graph.whole_run_folded_for_test();
        assert_eq!(folded.folded_through(), Some(seconds - 1 - keep));
        let folds = folded.folds();
        assert_eq!(folds, (seconds - keep) * (3 * names.len() + 1));

        record(&mut graph, seconds);
        let lines = graph.whole_run_lines(seconds);
        let folded = graph.whole_run_folded_for_test();
        assert_eq!(folded.folded_through(), Some(seconds - keep));
        assert_eq!(folded.folds() - folds, 3 * names.len() + 1);
        // Every request is in the answer.
        assert_eq!(requests_in(&lines), ((seconds + 1) * names.len()) as u64);
    }

    /// A metrics reset restarts the folded rates, not the users.
    #[test]
    fn a_reset_restarts_the_folded_rates() {
        let mut graph = GraphData::new();
        for second in 0..2_000 {
            graph.record_requests_per_second("GET /", second);
            graph.record_users_per_second(3, second);
            graph.prune_to_window(600);
        }
        graph.reset_rate_series(2_000);
        let lines = graph.whole_run_lines(1_999);
        assert!(lines.rps.iter().all(|&rate| rate == 0.0));
        assert!(lines.users.iter().all(|&users| users == 3));
    }

    /// A peak inside a point, whose last second has fewer users, is still
    /// the run's most users, folded or not.
    #[test]
    fn the_most_users_survive_a_point_that_ends_lower() {
        for prune in [false, true] {
            let mut graph = GraphData::new();
            for second in 0..2_000 {
                let users = if second == 1_001 { 20 } else { 5 };
                graph.record_users_per_second(users, second);
                if prune {
                    graph.prune_to_window(600);
                }
            }
            let lines = graph.whole_run_lines(1_999);
            assert_eq!(lines.width, 4);
            // Second 1,001 ends its point at 5 users.
            assert!(lines.users.iter().all(|&users| users == 5), "{:?}", prune);
            assert_eq!(lines.max_users, 20, "{:?}", prune);
        }
    }
}
