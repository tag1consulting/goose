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
//! goes at once. A changed rate takes effect on the next claim: it moves the
//! slots already handed out to the new rate, and wakes the users waiting for
//! them to move theirs.

use std::convert::TryFrom;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::Notify;
use tokio::time::{self, Instant};

use crate::goose::TransactionError;

/// The largest throttle, in requests per second, that the command line, the
/// Controllers and the dashboard accept: a running throttle can go anywhere
/// from 1 to this.
pub(crate) const MAX_THROTTLE: usize = 1_000_000;

/// Nanoseconds in a second.
const NANOS: u64 = 1_000_000_000;

/// The live throttle's rate, in requests a second, which the main loop
/// changes while the run goes on (from a Controller, the dashboard or a
/// Gaggle manager). The throttle reads it at every claim.
pub(crate) type ThrottleRate = Arc<AtomicUsize>;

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
    /// The live rate.
    rate: ThrottleRate,
    /// The rate `arrival` was last moved on at. A claim that finds the live
    /// rate differs rescales the slots already handed out to the new rate.
    applied: AtomicUsize,
    /// Set when the load test is over: every claim from then on is refused.
    stopped: AtomicBool,
    /// Wakes every user sleeping until its slot: when the load test is over,
    /// and when the rate changed, so each rescales its slot.
    wake: Notify,
}

/// Why a claim was refused: the load test is over.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Stopped;

/// A request refused by the throttle at the end of the load test is canceled,
/// as when the throttle was a channel and the end closed it.
impl From<Stopped> for TransactionError {
    fn from(_: Stopped) -> Self {
        TransactionError::RequestCanceled {
            source: flume::SendError(true),
        }
    }
}

/// Starts a throttle of `rate` requests a second.
pub(crate) fn start(rate: usize) -> GooseThrottle {
    info!("[throttle]: allowing {rate} request(s) a second");
    GooseThrottle {
        shared: Arc::new(Shared {
            start: Instant::now(),
            arrival: AtomicU64::new(0),
            rate: Arc::new(AtomicUsize::new(rate)),
            applied: AtomicUsize::new(rate),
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

impl GooseThrottle {
    /// The live rate, shared with whatever changes it while the run goes on.
    pub(crate) fn rate(&self) -> ThrottleRate {
        self.shared.rate.clone()
    }

    /// Nanoseconds since the start.
    fn now(&self) -> u64 {
        self.shared.start.elapsed().as_nanos() as u64
    }

    /// Claims the next slot and returns once it comes, with the time the
    /// throttle released it: its slot, or now if the slot has passed. The
    /// user wakes then, or as soon after as the runtime's timer, which counts
    /// whole milliseconds, fires. When the load test is over, or ends while
    /// the user waits, returns `Stopped` at once.
    pub(crate) async fn wait(&self) -> Result<Instant, Stopped> {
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
                None => self
                    .claim(now, false)
                    .expect("a claim that may wait is never refused"),
                // Woken while waiting: the slot follows a changed rate.
                Some((slot, rate)) => {
                    let applied = shared.applied.load(Ordering::Acquire);
                    (rescale(slot, now, rate, applied), applied)
                }
            };
            if slot <= now {
                return Ok(shared.start + time::Duration::from_nanos(now));
            }
            claimed = Some((slot, rate));
            tokio::select! {
                _ = time::sleep_until(shared.start + time::Duration::from_nanos(slot)) => {
                    return Ok(shared.start + time::Duration::from_nanos(slot));
                }
                _ = &mut woken => {}
            }
        }
    }

    /// Claims the next slot at `now`, nanoseconds since the start, and
    /// returns it with the rate it was claimed at. The slot is the arrival
    /// time, or as far back as one second of the live rate allows, whichever
    /// is later; the arrival time moves on one interval of the rate from
    /// there. With `at_once`, a slot still to come is not taken: `None`.
    fn claim(&self, now: u64, at_once: bool) -> Option<(u64, usize)> {
        let shared = &*self.shared;
        // The rate is never 0: the command line, the Controllers and the
        // dashboard refuse it, and 0 here would mean no throttle at all.
        let rate = shared.rate.load(Ordering::Relaxed).clamp(1, NANOS as usize);
        // The first claim at a new rate moves the slots handed out at the old
        // one, so a change takes effect at once, and wakes the users waiting
        // for them to move theirs.
        let applied = shared.applied.load(Ordering::Acquire);
        if applied != rate
            && shared
                .applied
                .compare_exchange(applied, rate, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            let mut at = shared.arrival.load(Ordering::Relaxed);
            while let Err(actual) = shared.arrival.compare_exchange_weak(
                at,
                rescale(at, now, applied, rate),
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                at = actual;
            }
            shared.wake.notify_waiters();
        }
        let rate64 = rate as u64;
        let interval = NANOS / rate64;
        // One second of the rate at once: this slot and `rate - 1` more.
        let tolerance = interval * (rate64 - 1);
        let mut current = shared.arrival.load(Ordering::Relaxed);
        loop {
            let slot = current.max(now.saturating_sub(tolerance));
            if at_once && slot > now {
                return None;
            }
            match shared.arrival.compare_exchange_weak(
                current,
                slot + interval,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some((slot, rate)),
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

    /// How many slots users get at once, without waiting: the burst.
    fn burst(throttle: &GooseThrottle) -> usize {
        let mut sent = 0;
        while throttle.claim(throttle.now(), true).is_some() {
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
    /// 400 a second the burst is 400, and lowered to 50 after a quiet spell
    /// it is 50.
    #[tokio::test]
    async fn the_burst_follows_the_rate() {
        let test = async {
            let throttle = start(100);
            burst(&throttle);
            throttle.rate().store(400, Ordering::Relaxed);
            tokio::time::sleep(QUIET).await;
            assert_eq!(burst(&throttle), 400, "a burst at 400 a second");
            tokio::time::sleep(QUIET).await;
            throttle.rate().store(50, Ordering::Relaxed);
            tokio::time::sleep(QUIET).await;
            assert_eq!(burst(&throttle), 50, "a burst at 50 a second");
            throttle.stop();
        };
        tokio::time::timeout(time::Duration::from_secs(30), test)
            .await
            .expect("within 30 seconds");
    }

    /// A throttle started at 1 a second rises to 1,000, 1,000 times its
    /// start: both its rate and its burst follow.
    #[tokio::test]
    async fn a_throttle_rises_past_100_times_its_start() {
        let test = async {
            let throttle = start(1);
            burst(&throttle);
            throttle.rate().store(1_000, Ordering::Relaxed);
            near(
                "sent over 2 s at 1,000 a second",
                sent_over(&throttle, 2.0).await,
                2_000,
                5,
            );
            tokio::time::sleep(QUIET).await;
            assert_eq!(burst(&throttle), 1_000, "a burst at 1,000 a second");
            throttle.stop();
        };
        tokio::time::timeout(time::Duration::from_secs(30), test)
            .await
            .expect("within 30 seconds");
    }

    /// With an unchanged rate the throttle behaves exactly as a fixed one:
    /// one slot free at the start, none once taken, one second of the rate
    /// after a quiet spell, and the rate held while users send.
    #[tokio::test]
    async fn an_unchanged_rate_is_a_fixed_throttle() {
        let test = async {
            let throttle = start(200);
            assert_eq!(burst(&throttle), 1, "one slot free at the start");
            assert_eq!(burst(&throttle), 0, "no free slots once taken");
            tokio::time::sleep(QUIET).await;
            assert_eq!(burst(&throttle), 200, "a burst at 200 a second");
            near(
                "sent over 2 s at 200 a second",
                sent_over(&throttle, 2.0).await,
                400,
                5,
            );
            throttle.stop();
        };
        tokio::time::timeout(time::Duration::from_secs(30), test)
            .await
            .expect("within 30 seconds");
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
                tokio::spawn(async move {
                    let mut released = Vec::new();
                    while let Ok(released_at) = throttle.wait().await {
                        released.push((released_at, Instant::now()));
                    }
                    released
                })
            })
            .collect()
    }

    /// At a steady 10,000 a second with 1,000 users waiting, no 10 ms
    /// window releases more than 100 requests plus 2: the throttle spreads
    /// its releases over the second rather than in clumps. The windows follow
    /// one another from a second after the start, and count each request at
    /// the time the throttle released it. No user wakes before its release;
    /// each wakes at the runtime timer's next whole millisecond after it, so
    /// counted by when users woke the windows hold 1 ms clumps of about 10.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn no_10_ms_window_releases_more_than_the_rate() {
        let test = async {
            let throttle = start(10_000);
            let users = users_waiting(&throttle, 1_000);
            time::sleep(time::Duration::from_secs(3)).await;
            throttle.stop();
            let mut released: Vec<(Instant, Instant)> = Vec::new();
            for user in users {
                released.extend(user.await.unwrap());
            }
            for (at, woke) in &released {
                assert!(woke >= at, "a user woke before its release");
            }
            let from = throttle.shared.start + time::Duration::from_secs(1);
            let to = throttle.shared.start + time::Duration::from_millis(2_900);
            let window = time::Duration::from_millis(10);
            let most = |times: &[Instant]| {
                let mut most = 0;
                let mut at = from;
                while at + window <= to {
                    let count = times
                        .iter()
                        .filter(|&&t| t >= at && t < at + window)
                        .count();
                    most = most.max(count);
                    at += window;
                }
                most
            };
            let at: Vec<Instant> = released.iter().map(|r| r.0).collect();
            let woke: Vec<Instant> = released.iter().map(|r| r.1).collect();
            let (most_at, most_woke) = (most(&at), most(&woke));
            println!(
                "10 ms windows at 10,000 a second: at most {} released, {} woke",
                most_at, most_woke
            );
            assert!(
                most_at <= 102,
                "a 10 ms window released {} requests",
                most_at
            );
        };
        tokio::time::timeout(time::Duration::from_secs(30), test)
            .await
            .expect("within 30 seconds");
    }

    /// Over 2 s, users waiting on the throttle get within 2% of the rate
    /// asked: 1,000, 10,000 and 100,000 a second.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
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
                let mut count = 0;
                for user in users {
                    count += user
                        .await
                        .unwrap()
                        .iter()
                        .filter(|(_, woke)| *woke >= from && *woke < to)
                        .count();
                }
                near(
                    &format!("held over 2 s at {rate} a second"),
                    count,
                    rate * 2,
                    2,
                );
            }
        };
        tokio::time::timeout(time::Duration::from_secs(30), test)
            .await
            .expect("within 30 seconds");
    }

    /// Users waiting on the throttle when the load test ends all return
    /// `Stopped`, which a user turns into `RequestCanceled`, within 50 ms.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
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
                        TransactionError::RequestCanceled { .. }
                    ));
                    canceled += 1;
                    let after = at.duration_since(ended);
                    assert!(
                        after <= time::Duration::from_millis(50),
                        "canceled {:?} after the end",
                        after
                    );
                }
            }
            // The one free slot at the start went through.
            assert_eq!(canceled, 999, "every user still waiting is canceled");
            // A claim after the end is refused at once.
            assert_eq!(throttle.wait().await, Err(Stopped));
        };
        tokio::time::timeout(time::Duration::from_secs(30), test)
            .await
            .expect("within 30 seconds");
    }

    /// Users already waiting for slots at a low rate follow a raised one:
    /// 100 users waiting at 1 a second, with slots up to 100 s away, are all
    /// released within half a second of the rate going to 1,000 a second.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn users_waiting_follow_a_raised_rate() {
        let test = async {
            let throttle = start(1);
            let waiting: Vec<_> = (0..100)
                .map(|_| {
                    let throttle = throttle.clone();
                    tokio::spawn(async move { throttle.wait().await.map(|_| Instant::now()) })
                })
                .collect();
            time::sleep(time::Duration::from_millis(200)).await;
            let raised = Instant::now();
            throttle.rate().store(1_000, Ordering::Relaxed);
            // The change takes effect on the next claim.
            let _ = throttle.wait().await;
            for user in waiting {
                let at = user.await.unwrap().expect("released, not canceled");
                assert!(
                    at <= raised + time::Duration::from_millis(500),
                    "released {:?} after the rate was raised",
                    at.saturating_duration_since(raised)
                );
            }
            throttle.stop();
        };
        tokio::time::timeout(time::Duration::from_secs(30), test)
            .await
            .expect("within 30 seconds");
    }
}
