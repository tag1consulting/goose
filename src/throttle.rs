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
//! users waiting for them to move theirs, each from the instant of the change.

use std::collections::VecDeque;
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

/// The arrival time while [`GooseThrottle::set_rate`] moves it to a new rate:
/// no claim succeeds until the moved arrival time replaces it.
const CHANGING: u64 = u64::MAX;

/// How many rate changes the throttle remembers, so a user that slept
/// through several moves its slot through each in turn.
const CHANGES_KEPT: usize = 256;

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
    /// since `start`, or `CHANGING` while the rate changes.
    arrival: AtomicU64,
    /// The live rate, in requests a second. Claims read it with no lock;
    /// only [`GooseThrottle::set_rate`] writes it, while `arrival` is
    /// `CHANGING`, so a claim always pairs a rate with its arrival time.
    rate: AtomicUsize,
    /// How many times the rate has changed; written with `rate`.
    epoch: AtomicU64,
    /// The last rate changes, held by [`GooseThrottle::set_rate`] while it
    /// changes the rate, so two changes never move `arrival` from a rate
    /// the other already replaced. Claims never take it; a user woken by a
    /// change takes it to move its slot.
    changes: Mutex<VecDeque<Change>>,
    /// Set when the load test is over: every claim from then on is refused.
    stopped: AtomicBool,
    /// Wakes every user sleeping until its slot: when the load test is over,
    /// and when the rate changed, so each rescales its slot.
    wake: Notify,
}

/// A change of rate: its epoch, when it happened in nanoseconds since the
/// start, and the rates it went from and to.
#[derive(Debug, Clone, Copy)]
struct Change {
    epoch: u64,
    at: u64,
    from: usize,
    to: usize,
}

/// A claimed slot, in nanoseconds since the start, with the rate and the
/// epoch it was claimed at.
#[derive(Debug, Clone, Copy)]
struct Slot {
    at: u64,
    rate: usize,
    epoch: u64,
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
            rate: AtomicUsize::new(in_range(rate)),
            epoch: AtomicU64::new(0),
            changes: Mutex::new(VecDeque::new()),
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
/// arrival time moves on one interval of the rate from there, rounded up to
/// a whole nanosecond so the throttle never goes above the rate.
fn next_slot(arrival: u64, now: u64, rate: usize) -> (u64, u64) {
    let rate64 = rate as u64;
    let interval = NANOS.div_ceil(rate64);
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
            let mut changes = shared
                .changes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let old = shared.rate.load(Ordering::Relaxed);
            if old == rate {
                return;
            }
            // No claim succeeds from here until the moved arrival time is
            // stored, so every claim pairs the old rate with the old arrival
            // time or the new rate with the new one.
            let at = shared.arrival.swap(CHANGING, Ordering::AcqRel);
            #[cfg(test)]
            tests::changing(self);
            let now = self.now();
            let epoch = shared.epoch.load(Ordering::Relaxed) + 1;
            shared.rate.store(rate, Ordering::Relaxed);
            shared.epoch.store(epoch, Ordering::Relaxed);
            if changes.len() == CHANGES_KEPT {
                changes.pop_front();
            }
            changes.push_back(Change {
                epoch,
                at: now,
                from: old,
                to: rate,
            });
            shared
                .arrival
                .store(rescale(at, now, old, rate), Ordering::Release);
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
        let mut claimed: Option<Slot> = None;
        loop {
            // Made before the stop flag is read and the slot claimed, so a
            // stop or a rate change from then on still wakes this user: a
            // `Notified` sees every `notify_waiters` after it was made.
            let woken = shared.wake.notified();
            tokio::pin!(woken);
            if shared.stopped.load(Ordering::Acquire) {
                return Err(Stopped);
            }
            let now = self.now();
            let slot = match claimed {
                None => self.claim(now),
                // Woken while waiting: the slot follows the changed rate.
                Some(slot) => self.follow(slot, now),
            };
            if slot.at <= now {
                #[cfg(test)]
                tests::released(shared.start + time::Duration::from_nanos(now));
                return Ok(());
            }
            claimed = Some(slot);
            // A wake comes first: when it and the slot are both due, the
            // user checks for a stop or a lower rate before it goes.
            tokio::select! {
                biased;
                _ = &mut woken => {}
                _ = time::sleep_until(shared.start + time::Duration::from_nanos(slot.at)) => {
                    #[cfg(test)]
                    tests::released(shared.start + time::Duration::from_nanos(slot.at));
                    return Ok(());
                }
            }
        }
    }

    /// Claims the next slot at `now`, nanoseconds since the start.
    fn claim(&self, now: u64) -> Slot {
        let shared = &*self.shared;
        let mut current = shared.arrival.load(Ordering::Acquire);
        loop {
            if current == CHANGING {
                // The rate is changing: wait the few instructions it takes.
                std::hint::spin_loop();
                current = shared.arrival.load(Ordering::Acquire);
                continue;
            }
            // Read after the arrival time, which a change stores last: a
            // claim that succeeds used the rate that goes with it.
            let rate = in_range(shared.rate.load(Ordering::Relaxed));
            let epoch = shared.epoch.load(Ordering::Relaxed);
            let (at, next) = next_slot(current, now, rate);
            match shared.arrival.compare_exchange_weak(
                current,
                next,
                Ordering::Release,
                Ordering::Acquire,
            ) {
                Ok(_) => return Slot { at, rate, epoch },
                Err(actual) => current = actual,
            }
        }
    }

    /// `slot` moved through every rate change since it was claimed, each
    /// from the instant it happened, as `set_rate` moved the arrival time.
    /// If the throttle no longer remembers them all, the slot moves from its
    /// rate to the live one from `now`.
    fn follow(&self, slot: Slot, now: u64) -> Slot {
        let shared = &*self.shared;
        let changes = shared
            .changes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let live = Slot {
            at: slot.at,
            rate: in_range(shared.rate.load(Ordering::Relaxed)),
            epoch: shared.epoch.load(Ordering::Relaxed),
        };
        if live.epoch == slot.epoch {
            return slot;
        }
        match changes.front() {
            Some(first) if first.epoch <= slot.epoch + 1 => changes
                .iter()
                .filter(|change| change.epoch > slot.epoch)
                .fold(slot, |slot, change| Slot {
                    at: rescale(slot.at, change.at, change.from, change.to),
                    rate: change.to,
                    epoch: change.epoch,
                }),
            _ => Slot {
                at: rescale(slot.at, now, slot.rate, live.rate),
                ..live
            },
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
    use std::cell::RefCell;
    use std::future::Future;
    use std::pin::Pin;
    use std::task::Poll;

    tokio::task_local! {
        /// When the throttle released the last request this task waited
        /// for, set by `wait` in tests.
        static RELEASED: std::cell::Cell<Option<Instant>>;
    }

    /// What `set_rate` runs in the middle of a change, in tests.
    type OnChange = Box<dyn FnMut(&GooseThrottle)>;

    thread_local! {
        /// Run by `set_rate` while the arrival time is `CHANGING`, on this
        /// thread.
        static ON_CHANGE: RefCell<Option<OnChange>> = RefCell::new(None);
    }

    /// Called by `wait` as it returns a slot: records when the throttle
    /// released it, its slot or now if the slot had passed, for the task
    /// waiting, if it runs inside `RELEASED.scope`.
    pub(super) fn released(at: Instant) {
        let _ = RELEASED.try_with(|released| released.set(Some(at)));
    }

    /// Called by `set_rate` in the middle of a change: runs `ON_CHANGE`.
    pub(super) fn changing(throttle: &GooseThrottle) {
        ON_CHANGE.with(|on_change| {
            if let Some(on_change) = on_change.borrow_mut().as_mut() {
                on_change(throttle);
            }
        });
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
        let mut current = shared.arrival.load(Ordering::Acquire);
        loop {
            if current == CHANGING {
                return false;
            }
            let rate = in_range(shared.rate.load(Ordering::Relaxed));
            let (slot, next) = next_slot(current, now, rate);
            if slot > now {
                return false;
            }
            match shared.arrival.compare_exchange_weak(
                current,
                next,
                Ordering::Release,
                Ordering::Acquire,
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

    /// Runs `test`, failing it if it takes 30 s. On the paused clock a user
    /// that never returns moves time straight to the 30 s, so the guard
    /// turns a hang into a failure at once.
    async fn within_30_s(test: impl Future<Output = ()>) {
        time::timeout(time::Duration::from_secs(30), test)
            .await
            .expect("within 30 seconds");
    }

    /// Polls `wait` once.
    async fn poll_once(
        wait: &mut Pin<Box<impl Future<Output = Result<(), Stopped>>>>,
    ) -> Poll<Result<(), Stopped>> {
        futures::poll!(wait.as_mut())
    }

    const QUIET: time::Duration = time::Duration::from_millis(1_500);

    /// Every slot is at least `1 / rate` after the one before, so no rate
    /// runs above itself, also one that does not divide a second into whole
    /// nanoseconds: 999,999 a second goes no faster than 999,999.
    #[test]
    fn no_rate_runs_above_itself() {
        for rate in [1, 3, 7, 333_333, 600_000, 999_999, 1_000_000, 1_000_000_000] {
            let (slot, next) = next_slot(0, 0, rate);
            assert!(
                (next - slot) * rate as u64 >= NANOS,
                "{rate} a second: slots {} ns apart",
                next - slot
            );
        }
    }

    /// No claim succeeds while the rate changes, so none pairs the new rate
    /// with the arrival time of the old: a claim made then gets a slot on
    /// the new schedule once the change is done, not one a second away.
    #[test]
    fn a_claim_during_a_rate_change_gets_the_new_schedule() {
        let throttle = start(1);
        assert_eq!(burst(&throttle), 1, "one slot free at the start");
        let claimed = Arc::new(Mutex::new(None));
        let claimer = Arc::new(Mutex::new(None));
        {
            let (claimed, claimer) = (claimed.clone(), claimer.clone());
            ON_CHANGE.with(|on_change| {
                *on_change.borrow_mut() = Some(Box::new(move |throttle: &GooseThrottle| {
                    let (throttle, slot) = (throttle.clone(), claimed.clone());
                    *claimer.lock().unwrap() = Some(std::thread::spawn(move || {
                        *slot.lock().unwrap() = Some(throttle.claim(throttle.now()));
                    }));
                    // Time enough for a claim that could succeed to do so.
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    assert!(
                        claimed.lock().unwrap().is_none(),
                        "a claim succeeded while the rate changed"
                    );
                }))
            });
        }
        throttle.set_rate(1_000);
        ON_CHANGE.with(|on_change| on_change.borrow_mut().take());
        let claimer = claimer.lock().unwrap().take().expect("the change ran");
        claimer.join().unwrap();
        let slot = claimed.lock().unwrap().take().expect("the claim ended");
        assert_eq!(slot.rate, 1_000);
        assert_eq!(slot.epoch, 1);
        assert!(
            slot.at < NANOS / 2,
            "a slot {} ns after the start, on the old schedule",
            slot.at
        );
        assert_eq!(
            throttle.shared.arrival.load(Ordering::Acquire),
            slot.at + 1_000_000,
            "the arrival time one interval of the new rate after the slot"
        );
    }

    /// A user waiting when the rate changes moves its slot from the instant
    /// of each change, not from when it next runs: raised from 1 to 1,000 a
    /// second at 200 ms, its 1 s slot moves to 200.8 ms, due when it runs at
    /// 210 ms; raised at 200 ms and lowered to 1 again at 200.5 ms, it moves
    /// to 500.5 ms, due when it runs at 600 ms.
    #[tokio::test(start_paused = true)]
    async fn users_waiting_move_their_slots_from_each_change() {
        let throttle = start(1);
        burst(&throttle);
        let mut wait = Box::pin(throttle.wait());
        assert!(poll_once(&mut wait).await.is_pending(), "waits for 1 s");
        time::advance(time::Duration::from_millis(200)).await;
        throttle.set_rate(1_000);
        time::advance(time::Duration::from_millis(10)).await;
        assert_eq!(poll_once(&mut wait).await, Poll::Ready(Ok(())));

        let throttle = start(1);
        burst(&throttle);
        let mut wait = Box::pin(throttle.wait());
        assert!(poll_once(&mut wait).await.is_pending(), "waits for 1 s");
        time::advance(time::Duration::from_millis(200)).await;
        throttle.set_rate(1_000);
        time::advance(time::Duration::from_micros(500)).await;
        throttle.set_rate(1);
        time::advance(time::Duration::from_micros(299_500)).await;
        assert!(poll_once(&mut wait).await.is_pending(), "due at 500.5 ms");
        time::advance(time::Duration::from_millis(100)).await;
        assert_eq!(poll_once(&mut wait).await, Poll::Ready(Ok(())));
    }

    /// A user whose old slot has passed by the time it runs still sees a
    /// stop or a lower rate first: stopped before its slot, it is refused,
    /// and lowered from 2 to 1 a second at 250 ms, its 500 ms slot moves to
    /// 750 ms. Each case runs 20 times, as either outcome was once a coin
    /// toss.
    #[tokio::test(start_paused = true)]
    async fn a_passed_slot_does_not_beat_a_stop_or_a_lower_rate() {
        for _ in 0..20 {
            let throttle = start(2);
            burst(&throttle);
            let mut wait = Box::pin(throttle.wait());
            assert!(poll_once(&mut wait).await.is_pending(), "waits for 500 ms");
            time::advance(time::Duration::from_millis(400)).await;
            throttle.stop();
            time::advance(time::Duration::from_millis(200)).await;
            assert_eq!(poll_once(&mut wait).await, Poll::Ready(Err(Stopped)));

            let throttle = start(2);
            burst(&throttle);
            let mut wait = Box::pin(throttle.wait());
            assert!(poll_once(&mut wait).await.is_pending(), "waits for 500 ms");
            time::advance(time::Duration::from_millis(250)).await;
            throttle.set_rate(1);
            time::advance(time::Duration::from_millis(350)).await;
            assert!(poll_once(&mut wait).await.is_pending(), "due at 750 ms");
            time::advance(time::Duration::from_millis(150)).await;
            assert_eq!(poll_once(&mut wait).await, Poll::Ready(Ok(())));
        }
    }

    /// After a quiet spell, users may send one second of the current rate
    /// at once, whatever the rate the run started at: raised from 100 to
    /// 400 a second the burst is exactly 400, and lowered to 50 it is 50.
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

    /// A throttle started at 1 a second follows a rise to 1,000: a slot
    /// every millisecond from 1 ms to 2 s, exactly 2,000, and a burst of
    /// exactly 1,000.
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

    /// An unchanged rate behaves as a fixed throttle: one slot free at the
    /// start, none once taken, a burst of one second of the rate after a
    /// quiet spell, and a slot every 5 ms for 2 s, exactly 400.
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

    /// At 10,000 a second with 1,000 users waiting, every 10 ms window
    /// releases exactly 100 requests, and each user wakes within the
    /// runtime timer's millisecond after its release: no clumps.
    #[tokio::test(start_paused = true)]
    async fn no_10_ms_window_releases_more_than_the_rate() {
        within_30_s(async {
            let throttle = start(10_000);
            let users = users_waiting(&throttle, 1_000);
            time::sleep(time::Duration::from_secs(3)).await;
            throttle.stop();
            let released = all_released(users).await;
            for (at, woke) in &released {
                assert!(woke >= at, "a user woke before its release");
                assert!(
                    *woke < *at + time::Duration::from_millis(1),
                    "a user woke {:?} after its release",
                    *woke - *at
                );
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
        })
        .await;
    }

    /// Over 2 s, 1,000 users waiting on the throttle get exactly the rate:
    /// twice 1,000, 10,000 and 100,000, counted by when they woke.
    #[tokio::test(start_paused = true)]
    async fn the_held_rate_is_exact() {
        within_30_s(async {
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
        })
        .await;
    }

    /// Users waiting on the throttle when the load test ends all return
    /// `Stopped`, which a user turns into `RequestCanceled`, at the instant
    /// it ended, and a claim after the end is refused at once.
    #[tokio::test(start_paused = true)]
    async fn users_waiting_at_the_end_are_canceled_at_once() {
        within_30_s(async {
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
            assert_eq!(throttle.wait().await, Err(Stopped));
        })
        .await;
    }

    /// 100 users waiting at 1 a second, raised to 1,000 a second at 200 ms,
    /// are released at exactly the slots `set_rate` moves theirs to,
    /// `200 ms + (slot - 200 ms) / 1,000`, and wake within the timer's
    /// millisecond after; the arrival time moves to 299.8 ms with no claim.
    #[tokio::test(start_paused = true)]
    async fn users_waiting_follow_a_raised_rate() {
        within_30_s(async {
            let throttle = start(1);
            let waiting: Vec<_> = (0..100)
                .map(|_| {
                    let throttle = throttle.clone();
                    tokio::spawn(RELEASED.scope(std::cell::Cell::new(None), async move {
                        wait_released(&throttle)
                            .await
                            .map(|released| (released, Instant::now()))
                    }))
                })
                .collect();
            time::sleep(time::Duration::from_millis(200)).await;
            let raised = Instant::now();
            throttle.set_rate(1_000);
            assert_eq!(
                throttle.shared.arrival.load(Ordering::Acquire),
                299_800_000,
                "the arrival time after the change"
            );
            let mut released = Vec::new();
            for user in waiting {
                let (at, woke) = user.await.unwrap().expect("released, not canceled");
                assert!(
                    woke >= at && woke < at + time::Duration::from_millis(1),
                    "woke {:?} after its release",
                    woke.saturating_duration_since(at)
                );
                released.push(at);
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
            assert_eq!(released, want, "released at the moved slots");
            throttle.stop();
        })
        .await;
    }

    /// The rate switched between 1,000 and 4,000 a second 10,000 times while
    /// 100 users claim, then set to 2,000, releases exactly 2,000 over the
    /// next second: each 200 us sleep ends on the timer's next whole
    /// millisecond, so every slot stays on an exact grid.
    #[tokio::test(start_paused = true)]
    async fn rate_changes_racing_claims_end_at_the_last_rate() {
        within_30_s(async {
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
        })
        .await;
    }

    /// Threads racing on the compare and swap lose no wakeup and no slot:
    /// 1,000 users on 4 threads at 100,000 a second all return once the
    /// throttle stops, with no more releases than the time to the stop
    /// allows and at least 90% of one second's. The one wall clock test, as
    /// only real threads race.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn threads_racing_on_the_claim_lose_nothing() {
        let rate = 100_000;
        let throttle = start(rate);
        let users = users_waiting(&throttle, 1_000);
        time::sleep(time::Duration::from_secs(1)).await;
        throttle.stop();
        let stopped = throttle.shared.start.elapsed();
        let released = time::timeout(time::Duration::from_secs(30), all_released(users))
            .await
            .expect("every user returns once the throttle stops")
            .len();
        let most = (stopped.as_nanos() as usize) * rate / NANOS as usize + 1;
        assert!(
            released <= most,
            "released {}, more than {} in {:?}",
            released,
            most,
            stopped
        );
        assert!(
            released >= rate * 9 / 10,
            "released {}, under 90% of {}",
            released,
            rate
        );
    }
}
