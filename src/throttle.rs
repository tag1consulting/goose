//! `--throttle-requests`: the most requests a second all users together make.
//!
//! The throttle is GCRA, the generic cell rate algorithm, on one shared
//! atomic: the "theoretical arrival time", in nanoseconds since the throttle
//! started, of the next request at the live rate. Before each throttled
//! request a user claims the next slot with a compare and swap that moves the
//! arrival time on by `1 / rate`, then sleeps until its slot if the slot is in
//! the future. No task runs between requests, and nothing is held per slot.
//!
//! The burst tolerance is one second of the rate in force when a slot is
//! claimed: after a quiet spell users may send that many requests at once,
//! and no more. At the start the arrival time is now, so at most one request
//! goes at once. A changed rate ([`GooseThrottle::set_rate`]) takes effect at
//! once: it moves the slots already handed out to the new rate, and wakes the
//! users waiting for them to move theirs.

use std::convert::TryFrom;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use tokio::time::{self, Instant};

use crate::goose::TransactionError;

/// The largest throttle, in requests per second, that the command line, the
/// Controllers and the dashboard accept: a running throttle can go anywhere
/// from 1 to this.
pub(crate) const MAX_THROTTLE: usize = 1_000_000;

/// Nanoseconds in a second.
const NANOS: u64 = 1_000_000_000;

/// The throttle every user of a run shares: cheap to clone, as each clone is
/// one reference to the same state.
#[derive(Clone, Debug)]
pub(crate) struct GooseThrottle {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    /// When the throttle started: the arrival time counts from here.
    start: Instant,
    /// The theoretical arrival time of the next request, in nanoseconds
    /// since `start`.
    arrival: AtomicU64,
    /// The live rate, in requests a second. Claims read it with no lock;
    /// only [`GooseThrottle::set_rate`] writes it.
    rate: AtomicUsize,
    /// Held by [`GooseThrottle::set_rate`] while it stores a new rate and
    /// moves `arrival` from the old rate to it, so two changes never move
    /// `arrival` from a rate the other already replaced. Claims never take
    /// it.
    changing: Mutex<()>,
    /// Set when the load test is over: every claim from then on is refused.
    stopped: AtomicBool,
    /// Wakes every user sleeping until its slot: when the load test is over,
    /// and when the rate changed, so each rescales its slot.
    wake: Notify,
}

/// Why a claim was refused: the load test is over.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Stopped;

/// A request refused by the throttle at the end of the load test is canceled.
impl From<Stopped> for TransactionError {
    fn from(_: Stopped) -> Self {
        TransactionError::RequestCanceled
    }
}

/// Starts a throttle of `rate` requests a second.
pub(crate) fn start(rate: usize) -> GooseThrottle {
    info!("[throttle]: allowing {rate} request(s) a second");
    GooseThrottle {
        shared: Arc::new(Shared {
            start: Instant::now(),
            arrival: AtomicU64::new(0),
            rate: AtomicUsize::new(rate),
            changing: Mutex::new(()),
            stopped: AtomicBool::new(false),
            wake: Notify::new(),
        }),
    }
}

/// `at`, nanoseconds since the start, moved so the time from `now` to it is
/// as many intervals of the rate `to` as it was of the rate `from`.
fn rescale(at: u64, now: u64, from: usize, to: usize) -> u64 {
    if at <= now || from == to {
        return at;
    }
    let ahead = u128::from(at - now) * from as u128 / to.max(1) as u128;
    now.saturating_add(u64::try_from(ahead).unwrap_or(u64::MAX))
}

/// A rate as the throttle uses it: never 0, as the command line, the
/// Controllers and the dashboard refuse it and 0 here would mean no
/// throttle at all, and at most one request a nanosecond.
fn in_range(rate: usize) -> usize {
    rate.clamp(1, NANOS as usize)
}

/// The slot a claim at `now` gets when the arrival time is `arrival` and the
/// rate `rate`, and the arrival time after it. The slot is the arrival time,
/// or as far back as one second of the rate allows, whichever is later; the
/// arrival time moves on one interval of the rate from there.
fn next_slot(arrival: u64, now: u64, rate: usize) -> (u64, u64) {
    let rate64 = rate as u64;
    let interval = NANOS / rate64;
    // One second of the rate at once: this slot and `rate - 1` more.
    let tolerance = interval * (rate64 - 1);
    let slot = arrival.max(now.saturating_sub(tolerance));
    (slot, slot + interval)
}

impl GooseThrottle {
    /// Changes the rate to `rate` requests a second, at once: the slots
    /// already handed out move to the new rate, and every user waiting for
    /// one wakes to move its own. The Controllers, the dashboard and a Gaggle
    /// worker's manager change the rate only through here.
    pub(crate) fn set_rate(&self, rate: usize) {
        let shared = &*self.shared;
        let rate = in_range(rate);
        {
            let _changing = shared
                .changing
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let old = shared.rate.load(Ordering::Relaxed);
            if old == rate {
                return;
            }
            shared.rate.store(rate, Ordering::Release);
            let now = self.now();
            let mut at = shared.arrival.load(Ordering::Relaxed);
            while let Err(actual) = shared.arrival.compare_exchange_weak(
                at,
                rescale(at, now, old, rate),
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                at = actual;
            }
        }
        shared.wake.notify_waiters();
    }

    /// Nanoseconds since the start.
    fn now(&self) -> u64 {
        self.shared.start.elapsed().as_nanos() as u64
    }

    /// Claims the next slot and returns once it comes: at its slot, or at
    /// once if the slot has passed. The user wakes then, or as soon after as
    /// the runtime's timer, which counts whole milliseconds, fires. When the
    /// load test is over, or ends while the user waits, returns `Stopped` at
    /// once.
    pub(crate) async fn wait(&self) -> Result<(), Stopped> {
        let shared = &*self.shared;
        let mut claimed = None;
        loop {
            // Registered before the stop flag is read and the slot claimed,
            // so a stop or a rate change from then on still wakes this user.
            let woken = shared.wake.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            if shared.stopped.load(Ordering::Acquire) {
                return Err(Stopped);
            }
            let now = self.now();
            let (slot, rate) = match claimed {
                None => self.claim(now),
                // Woken while waiting: the slot follows a changed rate.
                Some((slot, rate)) => {
                    let live = in_range(shared.rate.load(Ordering::Acquire));
                    (rescale(slot, now, rate, live), live)
                }
            };
            if slot <= now {
                #[cfg(test)]
                tests::released(shared.start + time::Duration::from_nanos(now));
                return Ok(());
            }
            claimed = Some((slot, rate));
            tokio::select! {
                _ = time::sleep_until(shared.start + time::Duration::from_nanos(slot)) => {
                    #[cfg(test)]
                    tests::released(shared.start + time::Duration::from_nanos(slot));
                    return Ok(());
                }
                _ = &mut woken => {}
            }
        }
    }

    /// Claims the next slot at `now`, nanoseconds since the start, and
    /// returns it with the rate it was claimed at.
    fn claim(&self, now: u64) -> (u64, usize) {
        let shared = &*self.shared;
        let mut current = shared.arrival.load(Ordering::Relaxed);
        loop {
            // Read again on every try: a try that lost to a rate change
            // claims at the new rate.
            let rate = in_range(shared.rate.load(Ordering::Relaxed));
            let (slot, next) = next_slot(current, now, rate);
            match shared.arrival.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return (slot, rate),
                Err(actual) => current = actual,
            }
        }
    }

    /// The load test is over: refuses every claim from now on and wakes
    /// every user waiting for its slot.
    pub(crate) fn stop(&self) {
        info!("[throttle]: load test complete, closing throttle");
        self.shared.stopped.store(true, Ordering::Release);
        self.shared.wake.notify_waiters();
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    tokio::task_local! {
        /// When the throttle released the last request this task waited
        /// for, set by `wait` in tests.
        static RELEASED: std::cell::Cell<Option<Instant>>;
    }

    /// Called by `wait` as it returns a slot: records when the throttle
    /// released it, its slot or now if the slot had passed, for the task
    /// waiting, if it runs inside `RELEASED.scope`.
    pub(super) fn released(at: Instant) {
        let _ = RELEASED.try_with(|released| released.set(Some(at)));
    }

    /// `wait`, and when the throttle released the request. Runs only inside
    /// `RELEASED.scope`.
    async fn wait_released(throttle: &GooseThrottle) -> Result<Instant, Stopped> {
        throttle.wait().await?;
        Ok(RELEASED
            .with(|released| released.take())
            .expect("wait records its release"))
    }

    /// Claims the next slot only if it has come, without waiting.
    fn try_claim(throttle: &GooseThrottle) -> bool {
        let shared = &*throttle.shared;
        let now = throttle.now();
        let mut current = shared.arrival.load(Ordering::Relaxed);
        loop {
            let rate = in_range(shared.rate.load(Ordering::Relaxed));
            let (slot, next) = next_slot(current, now, rate);
            if slot > now {
                return false;
            }
            match shared.arrival.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    /// How many slots users get at once, without waiting: the burst.
    fn burst(throttle: &GooseThrottle) -> usize {
        let mut sent = 0;
        while try_claim(throttle) {
            sent += 1;
        }
        sent
    }

    /// How many requests users sending as fast as they can make over
    /// `seconds`, after taking any burst first.
    async fn sent_over(throttle: &GooseThrottle, seconds: f64) -> usize {
        burst(throttle);
        let throttle = throttle.clone();
        let sending = tokio::spawn(async move {
            let mut sent = 0_usize;
            let end = Instant::now() + time::Duration::from_secs_f64(seconds);
            while let Ok(Ok(_)) = time::timeout_at(end, throttle.wait()).await {
                sent += 1;
            }
            sent
        });
        sending.await.unwrap()
    }

    /// Asserts `got` is within `percent` of `want`.
    fn near(what: &str, got: usize, want: usize, percent: usize) {
        let slack = (want * percent).div_ceil(100).max(2);
        assert!(
            got + slack >= want && got <= want + slack,
            "{}: {}, want {} within {}%",
            what,
            got,
            want,
            percent
        );
    }

    const QUIET: time::Duration = time::Duration::from_millis(1_500);

    /// After a quiet spell, users may send one second of the current rate
    /// at once, whatever the rate the run started at: raised from 100 to
    /// 400 a second the burst is exactly 400, and lowered to 50 after a
    /// quiet spell it is exactly 50.
    #[tokio::test(start_paused = true)]
    async fn the_burst_follows_the_rate() {
        let throttle = start(100);
        burst(&throttle);
        throttle.set_rate(400);
        time::sleep(QUIET).await;
        assert_eq!(burst(&throttle), 400, "a burst at 400 a second");
        time::sleep(QUIET).await;
        throttle.set_rate(50);
        time::sleep(QUIET).await;
        assert_eq!(burst(&throttle), 50, "a burst at 50 a second");
        throttle.stop();
    }

    /// A throttle started at 1 a second rises to 1,000, 1,000 times its
    /// start: both its rate and its burst follow. Users get a slot every
    /// millisecond from 1 ms to 2 s, exactly 2,000, and the burst is exactly
    /// 1,000.
    #[tokio::test(start_paused = true)]
    async fn a_throttle_rises_past_100_times_its_start() {
        let throttle = start(1);
        burst(&throttle);
        throttle.set_rate(1_000);
        assert_eq!(
            sent_over(&throttle, 2.0).await,
            2_000,
            "sent over 2 s at 1,000 a second"
        );
        time::sleep(QUIET).await;
        assert_eq!(burst(&throttle), 1_000, "a burst at 1,000 a second");
        throttle.stop();
    }

    /// With an unchanged rate the throttle behaves exactly as a fixed one:
    /// one slot free at the start, none once taken, one second of the rate
    /// after a quiet spell, and the rate held while users send, a slot every
    /// 5 ms for 2 s, exactly 400.
    #[tokio::test(start_paused = true)]
    async fn an_unchanged_rate_is_a_fixed_throttle() {
        let throttle = start(200);
        assert_eq!(burst(&throttle), 1, "one slot free at the start");
        assert_eq!(burst(&throttle), 0, "no free slots once taken");
        time::sleep(QUIET).await;
        assert_eq!(burst(&throttle), 200, "a burst at 200 a second");
        assert_eq!(
            sent_over(&throttle, 2.0).await,
            400,
            "sent over 2 s at 200 a second"
        );
        throttle.stop();
    }

    /// Spawns `users` tasks that each wait on `throttle` over and over until
    /// it stops, and returns the time of every release, unsorted, with the
    /// time its user woke.
    fn users_waiting(
        throttle: &GooseThrottle,
        users: usize,
    ) -> Vec<tokio::task::JoinHandle<Vec<(Instant, Instant)>>> {
        (0..users)
            .map(|_| {
                let throttle = throttle.clone();
                tokio::spawn(RELEASED.scope(std::cell::Cell::new(None), async move {
                    let mut released = Vec::new();
                    while let Ok(released_at) = wait_released(&throttle).await {
                        released.push((released_at, Instant::now()));
                    }
                    released
                }))
            })
            .collect()
    }

    /// Awaits every user task, and returns their releases together.
    async fn all_released(
        users: Vec<tokio::task::JoinHandle<Vec<(Instant, Instant)>>>,
    ) -> Vec<(Instant, Instant)> {
        let mut released = Vec::new();
        for user in users {
            released.extend(user.await.unwrap());
        }
        released
    }

    /// At a steady 10,000 a second with 1,000 users waiting, every 10 ms
    /// window releases exactly 100 requests: the throttle spreads its
    /// releases over the second rather than in clumps. The windows count
    /// each request at the time the throttle released it; no user wakes
    /// before that. The 30 s guard turns a user that never returns into a
    /// failure.
    #[tokio::test(start_paused = true)]
    async fn no_10_ms_window_releases_more_than_the_rate() {
        let test = async {
            let throttle = start(10_000);
            let users = users_waiting(&throttle, 1_000);
            time::sleep(time::Duration::from_secs(3)).await;
            throttle.stop();
            let released = all_released(users).await;
            for (at, woke) in &released {
                assert!(woke >= at, "a user woke before its release");
            }
            let from = throttle.shared.start + time::Duration::from_secs(1);
            let to = throttle.shared.start + time::Duration::from_millis(2_900);
            let window = time::Duration::from_millis(10);
            let mut at = from;
            while at + window <= to {
                let count = released
                    .iter()
                    .filter(|(t, _)| *t >= at && *t < at + window)
                    .count();
                assert_eq!(
                    count,
                    100,
                    "the 10 ms window {:?} after the start",
                    at - throttle.shared.start
                );
                at += window;
            }
        };
        time::timeout(time::Duration::from_secs(30), test)
            .await
            .expect("within 30 seconds");
    }

    /// Over 2 s, 1,000 users waiting on the throttle get exactly the rate
    /// asked: 1,000, 10,000 and 100,000 a second. Users wake at the timer's
    /// whole milliseconds, so the 2,000 milliseconds counted hold exactly
    /// twice the rate. The 30 s guard turns a user that never returns into
    /// a failure.
    #[tokio::test(start_paused = true)]
    async fn the_held_rate_is_within_2_percent() {
        let test = async {
            for rate in [1_000, 10_000, 100_000] {
                let throttle = start(rate);
                let users = users_waiting(&throttle, 1_000);
                // Past the start, then 2 s counted.
                time::sleep(time::Duration::from_millis(500)).await;
                let from = Instant::now();
                let to = from + time::Duration::from_secs(2);
                time::sleep_until(to + time::Duration::from_millis(100)).await;
                throttle.stop();
                let count = all_released(users)
                    .await
                    .iter()
                    .filter(|(_, woke)| *woke >= from && *woke < to)
                    .count();
                assert_eq!(count, rate * 2, "held over 2 s at {rate} a second");
            }
        };
        time::timeout(time::Duration::from_secs(30), test)
            .await
            .expect("within 30 seconds");
    }

    /// Users waiting on the throttle when the load test ends all return
    /// `Stopped`, which a user turns into `RequestCanceled`, at the instant
    /// it ended: none waits for its slot. The 30 s guard turns a user that
    /// never returns into a failure.
    #[tokio::test(start_paused = true)]
    async fn users_waiting_at_the_end_are_canceled_within_50_ms() {
        let test = async {
            // 1 a second: after the first, every user waits for seconds.
            let throttle = start(1);
            let waiting: Vec<_> = (0..1_000)
                .map(|_| {
                    let throttle = throttle.clone();
                    tokio::spawn(async move {
                        let result = throttle.wait().await;
                        (result, Instant::now())
                    })
                })
                .collect();
            time::sleep(time::Duration::from_millis(200)).await;
            let ended = Instant::now();
            throttle.stop();
            let mut canceled = 0;
            for user in waiting {
                let (result, at) = user.await.unwrap();
                if let Err(refused) = result {
                    assert!(matches!(
                        TransactionError::from(refused),
                        TransactionError::RequestCanceled
                    ));
                    canceled += 1;
                    assert_eq!(at, ended, "canceled after the end");
                }
            }
            // The one free slot at the start went through.
            assert_eq!(canceled, 999, "every user still waiting is canceled");
            // A claim after the end is refused at once.
            assert_eq!(throttle.wait().await, Err(Stopped));
        };
        time::timeout(time::Duration::from_secs(30), test)
            .await
            .expect("within 30 seconds");
    }

    /// Users already waiting for slots at a low rate follow a raised one:
    /// 100 users waiting at 1 a second, with slots 1 s to 99 s away, are
    /// released at exactly the slots the rescale gives when the rate goes
    /// to 1,000 a second at 200 ms: `200 ms + (slot - 200 ms) / 1,000`, the
    /// last at 298.8 ms. The arrival time moves to 299.8 ms with no claim
    /// after the change: `set_rate` moves the slots itself. The 30 s guard
    /// turns a user that never returns into a failure.
    #[tokio::test(start_paused = true)]
    async fn users_waiting_follow_a_raised_rate() {
        let test = async {
            let throttle = start(1);
            let waiting: Vec<_> = (0..100)
                .map(|_| {
                    let throttle = throttle.clone();
                    tokio::spawn(RELEASED.scope(std::cell::Cell::new(None), async move {
                        wait_released(&throttle).await
                    }))
                })
                .collect();
            time::sleep(time::Duration::from_millis(200)).await;
            let raised = Instant::now();
            throttle.set_rate(1_000);
            assert_eq!(
                throttle.shared.arrival.load(Ordering::Relaxed),
                299_800_000,
                "the arrival time after the change"
            );
            let mut released = Vec::new();
            for user in waiting {
                released.push(user.await.unwrap().expect("released, not canceled"));
            }
            released.sort();
            let start = throttle.shared.start;
            // The one free slot at the start, then the 99 slots 1 s apart,
            // moved to the new rate.
            let want: Vec<Instant> = std::iter::once(start)
                .chain((1..100_u64).map(|slot| {
                    let slot = start + time::Duration::from_secs(slot);
                    raised + (slot - raised) / 1_000
                }))
                .collect();
            assert_eq!(released, want, "released at the rescaled slots");
            throttle.stop();
        };
        time::timeout(time::Duration::from_secs(30), test)
            .await
            .expect("within 30 seconds");
    }

    /// Rate changes interleaved with claims leave the throttle at the last
    /// rate: one task switches the rate between 1,000 and 4,000 a second
    /// 10,000 times while 100 users claim, then sets 2,000, and the next
    /// second releases exactly 2,000. Each 200 us sleep between switches
    /// ends at the timer's next whole millisecond on the paused clock, so
    /// every slot stays on an exact grid and the count has no error. The
    /// 30 s guard turns a user that never returns into a failure.
    #[tokio::test(start_paused = true)]
    async fn rate_changes_racing_claims_end_at_the_last_rate() {
        let test = async {
            let throttle = start(1_000);
            let users = users_waiting(&throttle, 100);
            for change in 0..10_000_usize {
                throttle.set_rate([4_000, 1_000][change & 1]);
                time::sleep(time::Duration::from_micros(200)).await;
            }
            let from = Instant::now();
            throttle.set_rate(2_000);
            let to = from + time::Duration::from_secs(1);
            time::sleep_until(to + time::Duration::from_millis(100)).await;
            throttle.stop();
            let count = all_released(users)
                .await
                .iter()
                .filter(|(at, _)| *at > from && *at <= to)
                .count();
            assert_eq!(
                count, 2_000,
                "released over 1 s at 2,000 a second after 10,000 changes"
            );
        };
        time::timeout(time::Duration::from_secs(30), test)
            .await
            .expect("within 30 seconds");
    }

    /// Threads racing on the compare and swap lose no wakeup and no slot:
    /// 1,000 users on 4 threads claim at 100,000 a second for 1 s, every
    /// user returns once the throttle stops, and they get within 10% of
    /// 100,000. It is the one test on the wall clock, as only real threads
    /// race; its limits are loose so a busy host cannot fail it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn threads_racing_on_the_claim_lose_nothing() {
        let throttle = start(100_000);
        let users = users_waiting(&throttle, 1_000);
        time::sleep(time::Duration::from_secs(1)).await;
        throttle.stop();
        let released = time::timeout(time::Duration::from_secs(30), all_released(users))
            .await
            .expect("every user returns once the throttle stops");
        near(
            "released over 1 s at 100,000 a second",
            released.len(),
            100_000,
            10,
        );
    }
}
