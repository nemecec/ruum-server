//! Counts per key in windows of a fixed length, in the memory of this process (rate limits).
//!
//! The table holds at most `max` keys. When it is full, a new key takes the place of the key whose
//! window started first: a client that did nothing is never refused because others filled the
//! table, and the count that is lost is the one that would have ended soonest. Each call costs the
//! same however many keys there are: ended windows leave from the front of a queue.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::time::{Duration, Instant};

/// Counts per key ([module](self)).
#[derive(Debug)]
pub struct WindowCounts<K> {
    window: Duration,
    max: usize,
    counts: HashMap<K, (Instant, u32)>,
    /// The keys of `counts`, each once, in the order in which their windows started.
    order: VecDeque<K>,
    /// The latest time seen: callers read the clock before they take the lock of the table.
    latest: Option<Instant>,
}

impl<K: Clone + Eq + Hash> WindowCounts<K> {
    /// A table for windows of length `window` and at most `max` keys (at least one).
    pub fn new(window: Duration, max: usize) -> Self {
        Self {
            window,
            max: max.max(1),
            counts: HashMap::new(),
            order: VecDeque::new(),
            latest: None,
        }
    }

    /// Drops the windows that ended, and returns the time to use.
    fn advance(&mut self, now: Instant) -> Instant {
        let now = self.latest.map_or(now, |l| l.max(now));
        self.latest = Some(now);
        while let Some(k) = self.order.front() {
            if let Some((start, _)) = self.counts.get(k)
                && now.duration_since(*start) < self.window
            {
                break;
            }
            self.counts.remove(k);
            self.order.pop_front();
        }
        now
    }

    /// The count of `key` in its window and the time until that window ends; `None` without one.
    pub fn get(&mut self, key: &K, now: Instant) -> Option<(u32, Duration)> {
        let now = self.advance(now);
        let (start, n) = self.counts.get(key)?;
        Some((*n, self.window.saturating_sub(now.duration_since(*start))))
    }

    /// Adds one to the count of `key`. A key without a window gets one that starts now.
    pub fn add(&mut self, key: &K, now: Instant) {
        let now = self.advance(now);
        if let Some((_, n)) = self.counts.get_mut(key) {
            *n = n.saturating_add(1);
            return;
        }
        while self.counts.len() >= self.max {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.counts.remove(&oldest);
        }
        self.counts.insert(key.clone(), (now, 1));
        self.order.push_back(key.clone());
    }

    /// Takes one back from the count of `key`, if it still has one.
    pub fn take_back(&mut self, key: &K) {
        if let Some((_, n)) = self.counts.get_mut(key) {
            *n = n.saturating_sub(1);
        }
    }

    /// The number of keys in the table.
    pub fn len(&self) -> usize {
        self.counts.len()
    }

    /// Whether the table holds no key.
    pub fn is_empty(&self) -> bool {
        self.counts.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: Duration = Duration::from_secs(60);
    const S: Duration = Duration::from_secs(1);

    #[test]
    fn counts_end_with_their_window() {
        let mut t = WindowCounts::new(W, 10);
        let t0 = Instant::now();
        t.add(&"a", t0);
        t.add(&"a", t0 + S);
        assert_eq!(t.get(&"a", t0 + S), Some((2, W - S)));
        t.take_back(&"a");
        t.take_back(&"other");
        assert_eq!(t.get(&"a", t0 + S), Some((1, W - S)));
        assert_eq!(t.get(&"a", t0 + W), None);
        assert!(t.is_empty() && t.order.is_empty());
        // A clock value read before another caller's does not go back in time.
        t.add(&"b", t0 + W + S);
        t.add(&"c", t0 + W);
        assert_eq!(t.get(&"c", t0 + W), Some((1, W)));
    }

    /// A full table takes a new key and lets the oldest go; it never grows over its bound.
    #[test]
    fn a_full_table_makes_room_with_the_oldest() {
        let mut t = WindowCounts::new(W, 3);
        let t0 = Instant::now();
        for i in 0..100u32 {
            t.add(&i, t0 + S * (i / 10));
            assert!(t.len() <= 3 && t.order.len() == t.len(), "{i}");
        }
        for i in 97..100 {
            assert_eq!(t.get(&i, t0 + S * 9).map(|x| x.0), Some(1));
        }
        assert_eq!(t.get(&96, t0 + S * 9), None);
    }
}
