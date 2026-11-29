//! Response time buckets, in microseconds.
//!
//! One log linear scheme for every time: each power of two is split into 64
//! buckets of equal width, so every time below 128 µs has a bucket of its
//! own (the powers of two below 64 µs are narrower than 64 buckets, and
//! from 64 µs each bucket is 1 µs wide) and a bucket is never wider than
//! 1/64 of its lowest time. A bucket reports the time at its middle, at
//! most 1/128 (0.78%) away from any time it holds. From 1 µs to the default
//! 60 second `--timeout` there are 1,330 buckets; a timing data keeps only
//! those that hold a time.

/// Each power of two is split into `1 << SUB_BITS` buckets.
const SUB_BITS: u32 = 6;

/// Buckets per power of two.
const SUB_BUCKETS: u64 = 1 << SUB_BITS;

/// Every time below this has a bucket of its own.
const EXACT: u64 = SUB_BUCKETS << 1;

/// How many bits of `us` a bucket's width spans: 0 below [`EXACT`].
const fn width_bits(us: u64) -> u32 {
    if us < EXACT {
        0
    } else {
        63 - us.leading_zeros() - SUB_BITS
    }
}

/// The lowest time in the bucket that holds `us`, which keys the bucket.
pub(crate) fn bucket_floor(us: u64) -> u64 {
    let bits = width_bits(us);
    (us >> bits) << bits
}

/// The first time past the bucket that holds `us`.
pub(crate) fn bucket_end(us: u64) -> u64 {
    bucket_floor(us).saturating_add(1 << width_bits(us))
}

/// The time the bucket that holds `us` reports: its middle.
pub(crate) fn bucket_value(us: u64) -> u64 {
    bucket_floor(us) + ((1 << width_bits(us)) >> 1)
}

/// The bucket that holds `us`, counted from 0 µs. Never decreases as `us`
/// grows.
pub(crate) const fn bucket_index(us: u64) -> usize {
    let bits = width_bits(us);
    if bits == 0 {
        us as usize
    } else {
        (EXACT + (bits as u64 - 1) * SUB_BUCKETS + ((us >> bits) - SUB_BUCKETS)) as usize
    }
}

/// The bucket `bucket` starts, as [`bucket_index`] counts them, if it is the
/// lowest time of its bucket.
fn floor_index(bucket: u64) -> Option<usize> {
    let bits = width_bits(bucket);
    if bucket & ((1 << bits) - 1) == 0 {
        Some(bucket_index(bucket))
    } else {
        None
    }
}

/// The lowest time in bucket `index`, as [`bucket_index`] counts them.
pub(crate) const fn bucket_at(index: usize) -> u64 {
    let index = index as u64;
    if index < EXACT {
        index
    } else {
        let bits = (index - EXACT) / SUB_BUCKETS + 1;
        ((index - EXACT) % SUB_BUCKETS + SUB_BUCKETS) << bits
    }
}

/// The time `percent` of the counted times finished within: the value of the
/// bucket that holds the time at that rank, kept between the fastest and
/// slowest time measured, and those exactly at the first and last rank.
/// `buckets` are `(value, count)`, fastest first, and `total` their counts'
/// sum; 0 without times.
pub(crate) fn percentile(
    buckets: impl IntoIterator<Item = (u64, usize)>,
    total: usize,
    minimum: u64,
    maximum: u64,
    percent: f32,
) -> u64 {
    // In f64, which holds every count exactly (an f32 rounds counts past
    // 2^24), from the percent as written: 0.95 rather than the f32's
    // 0.94999999, so 10 times it is 9.5 and rounds up.
    let rank = (total as f64 * super::percent_as_written(percent)).round() as usize;
    match total {
        0 => 0,
        _ if rank >= total => maximum,
        _ if rank <= 1 => minimum,
        _ => super::response_time_percentile(buckets, total, minimum, maximum, percent),
    }
}

/// A sorted list this long moves into a dense array of counts.
const PLACED_FROM: usize = 32;

/// How many bucket indexes there are, as [`bucket_index`] counts them: the
/// slowest time's bucket, plus one.
const INDEXES: usize = bucket_index(u64::MAX) + 1;

/// The fastest time of every bucket, by index: what a dense list's buckets
/// are keyed by.
static FLOORS: [u64; INDEXES] = {
    let mut floors = [0; INDEXES];
    let mut index = 0;
    while index < INDEXES {
        floors[index] = bucket_at(index);
        index += 1;
    }
    floors
};

/// How many times fell in each bucket, keyed by the bucket's fastest time in
/// microseconds. Every time under 128 µs has a bucket of its own, and each
/// power of two above is split into 64; a bucket reports the time at its
/// middle, at most 1/128 (0.78%) off any time it holds. A user's batch fills
/// a list with a few dozen buckets a second, in the order its times came,
/// which every merge takes, and the metrics processor merges it into the
/// whole run's. Every other list is sorted, fastest first, until it holds
/// [`PLACED_FROM`] buckets; then it becomes an array of counts indexed by
/// [`bucket_index`], so a merge adds to a bucket without searching or
/// shifting. Either way it iterates, compares and serializes the same: as a
/// JSON object of bucket to count, as a `BTreeMap` would.
#[derive(Debug, Clone, Default)]
pub struct TimeBuckets {
    /// A batch, or a sorted list shorter than [`PLACED_FROM`]; empty once
    /// dense.
    list: Vec<(u64, usize)>,
    /// Once dense: the count of each bucket index, up to the slowest held,
    /// 0 for a bucket not held. A dense list holds only buckets keyed by
    /// their fastest time with a count above 0; any other is held in the
    /// sorted list.
    counts: Vec<usize>,
}

impl PartialEq for TimeBuckets {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}

impl Eq for TimeBuckets {}

impl TimeBuckets {
    /// No buckets.
    pub fn new() -> Self {
        TimeBuckets::default()
    }

    /// Add `count` to the bucket that starts at `bucket` microseconds. A
    /// count past `usize::MAX` saturates: only a Gaggle manager adding up
    /// every worker's buckets across names can reach it, and the Gaggle
    /// tests at the bounds would panic on a plain `+=`.
    pub(crate) fn add(&mut self, bucket: u64, count: usize) {
        if !self.counts.is_empty() {
            return self.add_dense(bucket, count);
        }
        // Times usually arrive near the slowest bucket so far.
        if let Some(last) = self.list.last_mut() {
            if last.0 == bucket {
                last.1 = last.1.saturating_add(count);
                return;
            }
            if last.0 < bucket {
                self.list.push((bucket, count));
                return self.dense_if_long();
            }
        }
        match self.list.binary_search_by_key(&bucket, |&(key, _)| key) {
            Ok(at) => self.list[at].1 = self.list[at].1.saturating_add(count),
            Err(at) => {
                self.list.insert(at, (bucket, count));
                self.dense_if_long();
            }
        }
    }

    /// Add `count` to the bucket that starts at `bucket` microseconds, in
    /// the dense array.
    fn add_dense(&mut self, bucket: u64, count: usize) {
        match floor_index(bucket) {
            Some(index) if count != 0 => {
                if index >= self.counts.len() {
                    self.counts.resize(index + 1, 0);
                }
                let held = &mut self.counts[index];
                *held = held.saturating_add(count);
            }
            _ => self.add_unplaced(bucket, count),
        }
    }

    /// Add a count of 0, or a time that is not its bucket's fastest, to a
    /// dense list: only the sorted list holds either, unless the bucket is
    /// already held.
    #[cold]
    fn add_unplaced(&mut self, bucket: u64, count: usize) {
        if self.get(&bucket).is_none() {
            self.make_sorted_list();
            self.add(bucket, count);
        }
    }

    /// Move a dense list back into the sorted list.
    fn make_sorted_list(&mut self) {
        self.list = self
            .iter()
            .map(|(&bucket, &count)| (bucket, count))
            .collect();
        self.counts = Vec::new();
    }

    /// Move a sorted list into the dense array once it is long, unless it
    /// holds a bucket the array cannot.
    fn dense_if_long(&mut self) {
        if self.list.len() < PLACED_FROM
            || !self
                .list
                .iter()
                .all(|&(bucket, count)| count != 0 && floor_index(bucket).is_some())
        {
            return;
        }
        let size = self
            .list
            .iter()
            .map(|&(bucket, _)| bucket_index(bucket))
            .max();
        self.counts = vec![0; size.map_or(0, |index| index + 1)];
        for (bucket, count) in std::mem::take(&mut self.list) {
            self.add_dense(bucket, count);
        }
    }

    /// Add `count` to the bucket that starts at `bucket` microseconds,
    /// leaving the list in the order its times came: a user's batch records
    /// times this way, and a merge takes them in any order.
    pub(crate) fn push(&mut self, bucket: u64, count: usize) {
        debug_assert!(self.counts.is_empty(), "a batch is never dense");
        if self.list.capacity() == 0 {
            // Room for a batch's times without growing a few times over.
            self.list.reserve(32);
        }
        self.list.push((bucket, count));
    }

    /// Add every bucket of `other`, in whatever order it holds them, handing
    /// each, as its fastest time and count, to `also`.
    pub(crate) fn merge(&mut self, other: &TimeBuckets, mut also: impl FnMut(u64, usize)) {
        if other.counts.is_empty() {
            for &(bucket, count) in &other.list {
                also(bucket, count);
                self.add(bucket, count);
            }
        } else if self.counts.is_empty() {
            for (&bucket, &count) in other {
                also(bucket, count);
                self.add(bucket, count);
            }
        } else {
            if self.counts.len() < other.counts.len() {
                self.counts.resize(other.counts.len(), 0);
            }
            for (index, (held, &count)) in self.counts.iter_mut().zip(&other.counts).enumerate() {
                if count != 0 {
                    also(FLOORS[index], count);
                    *held = held.saturating_add(count);
                }
            }
        }
    }

    /// Set the count of the bucket that starts at `bucket` microseconds.
    pub fn insert(&mut self, bucket: u64, count: usize) {
        if !self.counts.is_empty() {
            match floor_index(bucket) {
                Some(index) if count != 0 => {
                    if index >= self.counts.len() {
                        self.counts.resize(index + 1, 0);
                    }
                    self.counts[index] = count;
                    return;
                }
                _ => self.make_sorted_list(),
            }
        }
        match self.list.binary_search_by_key(&bucket, |&(key, _)| key) {
            Ok(at) => self.list[at].1 = count,
            Err(_) => self.add(bucket, count),
        }
    }

    /// The count of the bucket that starts at `bucket` microseconds.
    pub fn get(&self, bucket: &u64) -> Option<&usize> {
        if !self.counts.is_empty() {
            return floor_index(*bucket)
                .and_then(|index| self.counts.get(index))
                .filter(|&&count| count != 0);
        }
        self.list
            .binary_search_by_key(bucket, |&(key, _)| key)
            .ok()
            .map(|at| &self.list[at].1)
    }

    /// How many buckets hold a time.
    pub fn len(&self) -> usize {
        self.list.len() + self.counts.iter().filter(|&&count| count != 0).count()
    }

    /// Whether no bucket holds a time.
    pub fn is_empty(&self) -> bool {
        self.list.is_empty() && self.counts.is_empty()
    }

    /// Each bucket's fastest time and its count: fastest first, each once,
    /// except in a user's batch, which keeps the order its times came and
    /// may hold a bucket more than once.
    pub fn iter(&self) -> Iter<'_> {
        Iter {
            list: self.list.iter(),
            counts: self.counts.iter().enumerate(),
        }
    }
}

/// The buckets of a [`TimeBuckets`], as [`TimeBuckets::iter`] gives them.
#[derive(Debug, Clone)]
pub struct Iter<'a> {
    list: std::slice::Iter<'a, (u64, usize)>,
    counts: std::iter::Enumerate<std::slice::Iter<'a, usize>>,
}

impl<'a> Iterator for Iter<'a> {
    type Item = (&'a u64, &'a usize);

    fn next(&mut self) -> Option<Self::Item> {
        // At most one of the two holds anything.
        if let Some((bucket, count)) = self.list.next() {
            return Some((bucket, count));
        }
        self.counts
            .find(|&(_, &count)| count != 0)
            .map(|(index, count)| (&FLOORS[index], count))
    }
}

impl DoubleEndedIterator for Iter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if let Some((index, count)) = self.counts.rfind(|&(_, &count)| count != 0) {
            return Some((&FLOORS[index], count));
        }
        self.list.next_back().map(|(bucket, count)| (bucket, count))
    }
}

impl<'a> IntoIterator for &'a TimeBuckets {
    type Item = (&'a u64, &'a usize);
    type IntoIter = Iter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl std::ops::Index<&u64> for TimeBuckets {
    type Output = usize;

    fn index(&self, bucket: &u64) -> &usize {
        self.get(bucket).expect("no such bucket")
    }
}

impl std::iter::FromIterator<(u64, usize)> for TimeBuckets {
    fn from_iter<I: IntoIterator<Item = (u64, usize)>>(buckets: I) -> Self {
        let mut times = TimeBuckets::new();
        for (bucket, count) in buckets {
            times.add(bucket, count);
        }
        times
    }
}

impl serde::Serialize for TimeBuckets {
    /// Each bucket once, fastest first: a batch, which may hold a bucket
    /// more than once and out of order, is combined and sorted first.
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.list.windows(2).all(|pair| pair[0].0 < pair[1].0) {
            serializer.collect_map(self.iter())
        } else {
            let combined: TimeBuckets = self.list.iter().copied().collect();
            serializer.collect_map(combined.iter())
        }
    }
}

impl<'de> serde::Deserialize<'de> for TimeBuckets {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let map = std::collections::BTreeMap::<u64, usize>::deserialize(deserializer)?;
        Ok(map.into_iter().collect())
    }
}

/// BASE's `TimeBuckets` (main at fc840a6e), verbatim but for visibility, kept
/// as a test only copy: the property test and the timing test compare the
/// dense form with it.
#[cfg(test)]
#[allow(dead_code)]
mod base {
    use super::bucket_index;

    const PLACED_FROM: usize = 32;

    #[derive(Debug, Clone, Default)]
    pub(super) struct TimeBuckets {
        list: Vec<(u64, usize)>,
        /// Once the list has [`PLACED_FROM`] buckets: for each bucket index, as
        /// [`bucket_index`] counts them, its place in the list plus one, or 0
        /// when the list does not hold it.
        places: Vec<u32>,
    }

    impl PartialEq for TimeBuckets {
        fn eq(&self, other: &Self) -> bool {
            self.list == other.list
        }
    }

    impl Eq for TimeBuckets {}

    impl TimeBuckets {
        /// No buckets.
        pub(super) fn new() -> Self {
            TimeBuckets::default()
        }

        /// Add `count` to the bucket that starts at `bucket` microseconds. A
        /// count past `usize::MAX` saturates: only a Gaggle manager adding up
        /// every worker's buckets across names can reach it, and the Gaggle
        /// tests at the bounds would panic on a plain `+=`.
        pub(super) fn add(&mut self, bucket: u64, count: usize) {
            if !self.places.is_empty() {
                return self.add_placed(bucket, count);
            }
            // Times usually arrive near the slowest bucket so far.
            if let Some(last) = self.list.last_mut() {
                if last.0 == bucket {
                    last.1 = last.1.saturating_add(count);
                    return;
                }
                if last.0 < bucket {
                    self.list.push((bucket, count));
                    return self.place_if_long();
                }
            }
            match self.list.binary_search_by_key(&bucket, |&(key, _)| key) {
                Ok(at) => self.list[at].1 = self.list[at].1.saturating_add(count),
                Err(at) => {
                    self.list.insert(at, (bucket, count));
                    self.place_if_long();
                }
            }
        }

        /// Add `count` to the bucket that starts at `bucket` microseconds, by
        /// its place.
        fn add_placed(&mut self, bucket: u64, count: usize) {
            let index = bucket_index(bucket);
            if index >= self.places.len() {
                self.places.resize(index + 1, 0);
            }
            match self.places[index] {
                0 => {
                    let at = self
                        .list
                        .binary_search_by_key(&bucket, |&(key, _)| key)
                        .unwrap_err();
                    self.list.insert(at, (bucket, count));
                    self.place_from(at);
                }
                place => {
                    let held = &mut self.list[place as usize - 1].1;
                    *held = held.saturating_add(count);
                }
            }
        }

        /// Start keeping each bucket's place once the list is long.
        fn place_if_long(&mut self) {
            if self.list.len() >= PLACED_FROM {
                self.place_from(0);
            }
        }

        /// Note the place of every bucket from `at` in the list on.
        fn place_from(&mut self, at: usize) {
            if let Some(&(last, _)) = self.list.last() {
                let size = bucket_index(last) + 1;
                if self.places.len() < size {
                    self.places.resize(size, 0);
                }
            }
            for (place, &(bucket, _)) in self.list.iter().enumerate().skip(at) {
                self.places[bucket_index(bucket)] = place as u32 + 1;
            }
        }

        /// Add `count` to the bucket that starts at `bucket` microseconds,
        /// leaving the list in the order its times came: a user's batch records
        /// times this way, and a merge takes them in any order.
        pub(super) fn push(&mut self, bucket: u64, count: usize) {
            if self.list.capacity() == 0 {
                // Room for a batch's times without growing a few times over.
                self.list.reserve(32);
            }
            self.list.push((bucket, count));
        }

        /// Add every bucket of `other`, in whatever order it holds them, handing
        /// each, as its fastest time and count, to `also`.
        pub(super) fn merge(&mut self, other: &TimeBuckets, mut also: impl FnMut(u64, usize)) {
            for &(bucket, count) in &other.list {
                also(bucket, count);
                self.add(bucket, count);
            }
        }

        /// Set the count of the bucket that starts at `bucket` microseconds.
        pub(super) fn insert(&mut self, bucket: u64, count: usize) {
            match self.list.binary_search_by_key(&bucket, |&(key, _)| key) {
                Ok(at) => self.list[at].1 = count,
                Err(_) => self.add(bucket, count),
            }
        }

        /// The count of the bucket that starts at `bucket` microseconds.
        pub(super) fn get(&self, bucket: &u64) -> Option<&usize> {
            self.list
                .binary_search_by_key(bucket, |&(key, _)| key)
                .ok()
                .map(|at| &self.list[at].1)
        }

        /// How many buckets hold a time.
        pub(super) fn len(&self) -> usize {
            self.list.len()
        }

        /// Whether no bucket holds a time.
        pub(super) fn is_empty(&self) -> bool {
            self.list.is_empty()
        }

        /// Each bucket's fastest time and its count: fastest first, each once,
        /// except in a user's batch, which keeps the order its times came and
        /// may hold a bucket more than once.
        pub(super) fn iter(&self) -> impl Iterator<Item = (&u64, &usize)> + '_ {
            self.list.iter().map(|(bucket, count)| (bucket, count))
        }
    }

    impl std::iter::FromIterator<(u64, usize)> for TimeBuckets {
        fn from_iter<I: IntoIterator<Item = (u64, usize)>>(buckets: I) -> Self {
            let mut times = TimeBuckets::new();
            for (bucket, count) in buckets {
                times.add(bucket, count);
            }
            times
        }
    }

    impl serde::Serialize for TimeBuckets {
        /// Each bucket once, fastest first: a batch, which may hold a bucket
        /// more than once and out of order, is combined and sorted first.
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            if self.list.windows(2).all(|pair| pair[0].0 < pair[1].0) {
                serializer.collect_map(self.iter())
            } else {
                let combined: TimeBuckets = self.list.iter().copied().collect();
                serializer.collect_map(combined.iter())
            }
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn exact_below_128_microseconds() {
        for us in 0..EXACT {
            assert_eq!(bucket_floor(us), us);
            assert_eq!(bucket_value(us), us);
            assert_eq!(bucket_index(us), us as usize);
            assert_eq!(bucket_end(us), us + 1);
        }
        assert_eq!(bucket_floor(128), 128);
        assert_eq!(bucket_end(128), 130);
        assert_eq!(bucket_value(129), 129);
        assert_eq!(bucket_index(128), 128);
        assert_eq!(bucket_index(256), 192);
    }

    #[test]
    fn bucket_at_inverts_bucket_index() {
        for index in 0..2_000 {
            let floor = bucket_at(index);
            assert_eq!(bucket_index(floor), index);
            assert_eq!(bucket_floor(floor), floor);
        }
    }

    #[test]
    fn time_buckets_add_and_merge_as_a_map() {
        let mut rng: u64 = 7;
        let mut next = move || {
            rng = rng
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            bucket_floor((rng >> 33) % 5_000_000)
        };
        let mut reference = std::collections::BTreeMap::new();
        let mut merged = TimeBuckets::new();
        for size in [0, 1, 3, 40, 400, 2_000, 5] {
            let mut batch = TimeBuckets::new();
            for _ in 0..size {
                let bucket = next();
                batch.add(bucket, 1);
                *reference.entry(bucket).or_insert(0) += 1;
            }
            let mut seen = 0;
            merged.merge(&batch, |_, count| seen += count);
            assert_eq!(seen, size);
            let flat: Vec<(u64, usize)> = merged.iter().map(|(&b, &c)| (b, c)).collect();
            let expected: Vec<(u64, usize)> = reference.iter().map(|(&b, &c)| (b, c)).collect();
            assert_eq!(flat, expected);
        }
        // Pushed out of order, each bucket in two pieces, and merged: the
        // same buckets.
        let mut pushed = TimeBuckets::new();
        for (&bucket, &count) in merged.iter().rev() {
            pushed.push(bucket, count / 2);
            pushed.push(bucket, count - count / 2);
        }
        let mut from_pushed = TimeBuckets::new();
        from_pushed.merge(&pushed, |_, _| {});
        assert_eq!(from_pushed, merged);
        let json = serde_json::to_string(&merged).unwrap();
        assert_eq!(serde_json::from_str::<TimeBuckets>(&json).unwrap(), merged);
        assert_eq!(json, serde_json::to_string(&reference).unwrap());
    }

    /// A user's batch, pushed out of order with a bucket twice, serializes
    /// each bucket once with its whole count.
    #[test]
    fn a_pushed_batch_serializes_each_bucket_once() {
        let mut batch = TimeBuckets::new();
        batch.push(2_048, 1);
        batch.push(128, 2);
        batch.push(2_048, 3);
        let json = serde_json::to_string(&batch).unwrap();
        assert_eq!(json, r#"{"128":2,"2048":4}"#);
        let back: TimeBuckets = serde_json::from_str(&json).unwrap();
        assert_eq!(back.get(&128), Some(&2));
        assert_eq!(back.get(&2_048), Some(&4));
    }

    #[test]
    fn bucket_count_to_the_default_timeout() {
        assert_eq!(bucket_index(60_000_000) - bucket_index(1) + 1, 1_330);
        assert_eq!(bucket_end(u64::MAX), u64::MAX);
    }

    /// The buckets, as `(fastest time, count)`, in the order they iterate.
    fn flat<'a>(buckets: impl Iterator<Item = (&'a u64, &'a usize)>) -> Vec<(u64, usize)> {
        buckets.map(|(&bucket, &count)| (bucket, count)).collect()
    }

    /// A time from 1 µs to 60 s, log uniform, so every range of buckets
    /// gets some.
    fn random_time(rng: &mut impl rand::Rng) -> u64 {
        rng.random_range(0.0..60_000_000f64.ln()).exp() as u64
    }

    /// BASE's list and the dense form, fed the same 100,000 random times
    /// through adds, batches and merges in a random order, hold the same
    /// buckets at every step: the same iteration, JSON, length, counts and
    /// p50, p95, p99 and maximum.
    #[test]
    fn dense_matches_the_base_list() {
        use rand::{Rng, SeedableRng};
        let mut rng = rand::rngs::StdRng::seed_from_u64(375);
        // Three totals, as a run keeps one per request name.
        let mut new: Vec<TimeBuckets> = vec![TimeBuckets::new(); 3];
        let mut old: Vec<base::TimeBuckets> = vec![base::TimeBuckets::new(); 3];
        let mut bounds = [(u64::MAX, 0u64, 0usize); 3];
        let mut left = 100_000usize;
        let mut dense_seen = false;
        while left > 0 {
            let to = rng.random_range(0..3);
            match rng.random_range(0..10) {
                // A batch: pushed in the order its times came, then merged.
                0..=5 => {
                    let size = rng.random_range(1..=80).min(left);
                    let (mut new_batch, mut old_batch) =
                        (TimeBuckets::new(), base::TimeBuckets::new());
                    for _ in 0..size {
                        let us = random_time(&mut rng);
                        let (low, high, total) = &mut bounds[to];
                        (*low, *high, *total) = ((*low).min(us), (*high).max(us), *total + 1);
                        new_batch.push(bucket_floor(us), 1);
                        old_batch.push(bucket_floor(us), 1);
                    }
                    left -= size;
                    let (mut new_seen, mut old_seen) = (Vec::new(), Vec::new());
                    new[to].merge(&new_batch, |bucket, count| new_seen.push((bucket, count)));
                    old[to].merge(&old_batch, |bucket, count| old_seen.push((bucket, count)));
                    assert_eq!(new_seen, old_seen);
                }
                // Times added one at a time, some more than once.
                6..=8 => {
                    let size = rng.random_range(1..=20).min(left);
                    for _ in 0..size {
                        let us = random_time(&mut rng);
                        let (low, high, total) = &mut bounds[to];
                        (*low, *high, *total) = ((*low).min(us), (*high).max(us), *total + 1);
                        new[to].add(bucket_floor(us), 1);
                        old[to].add(bucket_floor(us), 1);
                    }
                    left -= size;
                }
                // One total moved into another, short or dense into short
                // or dense; the one moved starts again empty.
                _ => {
                    let from = rng.random_range(0..3);
                    if from == to {
                        continue;
                    }
                    let (new_from, old_from) = (new[from].clone(), old[from].clone());
                    let (mut new_seen, mut old_seen) = (Vec::new(), Vec::new());
                    new[to].merge(&new_from, |bucket, count| new_seen.push((bucket, count)));
                    old[to].merge(&old_from, |bucket, count| old_seen.push((bucket, count)));
                    assert_eq!(new_seen, old_seen);
                    let (low, high, total) = bounds[from];
                    let held = &mut bounds[to];
                    *held = (held.0.min(low), held.1.max(high), held.2 + total);
                    new[from] = TimeBuckets::new();
                    old[from] = base::TimeBuckets::new();
                    bounds[from] = (u64::MAX, 0, 0);
                }
            }
            for at in 0..3 {
                let (new, old) = (&new[at], &old[at]);
                dense_seen |= !new.counts.is_empty();
                assert_eq!(flat(new.iter()), flat(old.iter()));
                assert_eq!(new.len(), old.len());
                assert_eq!(new.is_empty(), old.is_empty());
            }
        }
        assert!(dense_seen, "no list became dense");
        for at in 0..3 {
            let (new, old) = (&new[at], &old[at]);
            assert!(!new.counts.is_empty() && new.list.is_empty());
            let json = serde_json::to_string(new).unwrap();
            assert_eq!(json, serde_json::to_string(old).unwrap());
            assert_eq!(&serde_json::from_str::<TimeBuckets>(&json).unwrap(), new);
            let (low, high, total) = bounds[at];
            for percent in [0.5, 0.95, 0.99, 1.0] {
                let values = |buckets: Vec<(u64, usize)>| {
                    buckets
                        .into_iter()
                        .map(|(bucket, count)| (bucket_value(bucket), count))
                };
                assert_eq!(
                    percentile(values(flat(new.iter())), total, low, high, percent),
                    percentile(values(flat(old.iter())), total, low, high, percent),
                );
            }
            for &(bucket, count) in &flat(old.iter()) {
                assert_eq!(new.get(&bucket), Some(&count));
                assert_eq!(new[&bucket], count);
            }
            assert_eq!(new.get(&(bucket_floor(70_000_000) + 1)), None);
            // A batch holding the same buckets, fastest first, is equal to
            // the dense form, both ways round.
            let mut batch = TimeBuckets::new();
            for (&bucket, &count) in new {
                batch.push(bucket, count);
            }
            assert!(batch.counts.is_empty());
            assert_eq!(&batch, new);
            assert_eq!(new, &batch);
            assert_eq!(
                flat(new.iter().rev()),
                flat(old.iter()).into_iter().rev().collect::<Vec<_>>()
            );
        }
    }

    /// The buckets a dense array cannot hold, a count of 0 or a time that
    /// is not its bucket's fastest, move it back into the sorted list, as
    /// BASE held them.
    #[test]
    fn dense_holds_only_counted_floors() {
        let mut new = TimeBuckets::new();
        let mut old = base::TimeBuckets::new();
        for index in 0..40 {
            new.add(bucket_at(index * 7), index + 1);
            old.add(bucket_at(index * 7), index + 1);
        }
        assert!(!new.counts.is_empty());
        // Adding 0 to a bucket held changes nothing.
        new.add(bucket_at(7), 0);
        old.add(bucket_at(7), 0);
        assert!(!new.counts.is_empty());
        new.insert(bucket_at(14), 9);
        old.insert(bucket_at(14), 9);
        assert_eq!(flat(new.iter()), flat(old.iter()));
        // A count of 0 for a new bucket.
        new.add(bucket_at(5), 0);
        old.add(bucket_at(5), 0);
        assert!(new.counts.is_empty());
        assert_eq!(flat(new.iter()), flat(old.iter()));
        assert_eq!(new.get(&bucket_at(5)), Some(&0));
        assert_eq!(new.len(), 41);
        let json = serde_json::to_string(&new).unwrap();
        assert_eq!(json, serde_json::to_string(&old).unwrap());
        // Counted again, it moves back into the dense array on the next new
        // bucket.
        new.add(bucket_at(5), 2);
        new.add(bucket_at(1_000), 1);
        assert!(!new.counts.is_empty());
        assert_eq!(new.get(&bucket_at(5)), Some(&2));
        // A time that is not its bucket's fastest, and a count set to 0.
        let mut list = new.clone();
        list.add(bucket_at(600) + 1, 3);
        assert!(list.counts.is_empty());
        assert_eq!(list.get(&(bucket_at(600) + 1)), Some(&3));
        assert_eq!(list.len(), new.len() + 1);
        let mut zero = new.clone();
        zero.insert(bucket_at(14), 0);
        assert!(zero.counts.is_empty());
        assert_eq!(zero.get(&bucket_at(14)), Some(&0));
        assert_eq!(zero.len(), new.len());
        // Saturating, as BASE.
        new.add(bucket_at(1_000), usize::MAX);
        assert_eq!(new.get(&bucket_at(1_000)), Some(&usize::MAX));
        let other = new.clone();
        new.merge(&other, |_, _| {});
        assert_eq!(new.get(&bucket_at(1_000)), Some(&usize::MAX));
        assert_eq!(new.get(&bucket_at(7)), Some(&4));
    }

    /// Merge timing, BASE's list against the dense form, in a release
    /// build: `cargo test --release --lib metrics::buckets::test::merge_timing -- --ignored --nocapture`.
    /// 1,000 user batches of 40 buckets merged into one long list, and one
    /// long list merged into another; times from 1 ms to 100 ms, log
    /// uniform, as a light test's responses.
    #[test]
    #[ignore]
    fn merge_timing() {
        use rand::{Rng, SeedableRng};
        use std::hint::black_box;
        use std::time::Instant;
        let mut rng = rand::rngs::StdRng::seed_from_u64(348);
        let mut time =
            || bucket_floor(rng.random_range(1_000f64.ln()..100_000f64.ln()).exp() as u64);
        let batches: Vec<Vec<u64>> = (0..1_000)
            .map(|_| {
                let mut batch = Vec::new();
                while batch.len() < 40 {
                    let bucket = time();
                    if !batch.contains(&bucket) {
                        batch.push(bucket);
                    }
                }
                batch
            })
            .collect();
        let long: Vec<u64> = (0..100_000).map(|_| time()).collect();
        let other: Vec<u64> = (0..100_000).map(|_| time()).collect();
        macro_rules! time_merges {
            ($kind:ty) => {{
                let fill = |times: &[u64]| {
                    let mut buckets = <$kind>::new();
                    for &bucket in times {
                        buckets.add(bucket, 1);
                    }
                    buckets
                };
                let batches: Vec<$kind> = batches
                    .iter()
                    .map(|times| {
                        let mut batch = <$kind>::new();
                        for &bucket in times {
                            batch.push(bucket, 1);
                        }
                        batch
                    })
                    .collect();
                let (start_long, start_other) = (fill(&long), fill(&other));
                let mut best_batch = f64::MAX;
                let mut best_long = f64::MAX;
                for _ in 0..20 {
                    let mut into = start_long.clone();
                    let started = Instant::now();
                    for batch in &batches {
                        into.merge(black_box(batch), |_, _| {});
                    }
                    black_box(&into);
                    let ns = started.elapsed().as_nanos() as f64 / batches.len() as f64;
                    best_batch = best_batch.min(ns);
                    let mut into = start_long.clone();
                    let started = Instant::now();
                    for _ in 0..1_000 {
                        into.merge(black_box(&start_other), |_, _| {});
                    }
                    black_box(&into);
                    let ns = started.elapsed().as_nanos() as f64 / 1_000.0;
                    best_long = best_long.min(ns);
                }
                (best_batch, best_long, start_long.len())
            }};
        }
        let (old_batch, old_long, old_len) = time_merges!(base::TimeBuckets);
        let (new_batch, new_long, new_len) = time_merges!(TimeBuckets);
        assert_eq!(old_len, new_len);
        println!(
            "merge timing, ns per merge, best of 20 passes; long lists hold {new_len} buckets"
        );
        println!(
            "  batch of 40 into a long list: base {old_batch:.1}, dense {new_batch:.1} ({:+.1}%)",
            (new_batch / old_batch - 1.0) * 100.0
        );
        println!(
            "  long list into a long list:   base {old_long:.1}, dense {new_long:.1} ({:+.1}%)",
            (new_long / old_long - 1.0) * 100.0
        );
    }
}
