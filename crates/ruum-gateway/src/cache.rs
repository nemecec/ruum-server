//! Bounded TTL caches that drop their least-recently-used entries when full and never empty all at
//! once (backlog G1A-3).
//!
//! Previously, every cache in the gateway called `HashMap::clear()` once it reached its cap, so a
//! burst of new host names, cookies or keys wiped every live tenant's cached answers at once.
//! [`LruTtlMap`] tracks access order with monotonic sequence numbers in a `VecDeque`, dropping
//! expired entries first and then only the oldest live entries needed to make room (O(1)
//! amortized).

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct Entry<V> {
    seq: u64,
    at: Instant,
    ttl: Duration,
    value: V,
}

/// A bounded map whose entries live for a bounded time (not thread-safe, see [`LruTtlMap`]).
pub(crate) struct Lru<K, V> {
    max: usize,
    next_seq: u64,
    entries: HashMap<K, Entry<V>>,
    /// `(seq, key)` in least-recently-used to most-recently-used order. Stale sequence numbers
    /// (entries that were updated, accessed again or invalidated) are skipped on pop and pruned
    /// when the queue grows past twice the cap.
    order: VecDeque<(u64, K)>,
}

impl<K: Hash + Eq + Clone, V> Lru<K, V> {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            max: max.max(1),
            next_seq: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn compact_if_needed(&mut self) {
        let limit = self.max.saturating_mul(2).saturating_add(64);
        if self.order.len() > limit {
            let entries = &self.entries;
            self.order
                .retain(|(seq, k)| entries.get(k).is_some_and(|e| e.seq == *seq));
        }
    }

    fn bump(&mut self, key: &K) -> u64 {
        self.next_seq = self.next_seq.wrapping_add(1);
        let seq = self.next_seq;
        self.order.push_back((seq, key.clone()));
        seq
    }

    pub(crate) fn get(&mut self, key: &K, now: Instant) -> Option<&V> {
        let expired = self
            .entries
            .get(key)
            .is_some_and(|e| now.duration_since(e.at) >= e.ttl);
        if expired {
            self.entries.remove(key);
            return None;
        }
        if !self.entries.contains_key(key) {
            return None;
        }
        let already_newest = self
            .entries
            .get(key)
            .is_some_and(|e| self.order.back().is_some_and(|(s, _)| *s == e.seq));
        if !already_newest {
            let seq = self.bump(key);
            if let Some(e) = self.entries.get_mut(key) {
                e.seq = seq;
            }
            self.compact_if_needed();
        }
        self.entries.get(key).map(|e| &e.value)
    }

    /// Drops expired entries sitting at the front of `order` (bounded work), and if the map is
    /// still at capacity for a new key, drops the least-recently-used live entries until there is
    /// room for one more. Never clears the map at once.
    fn make_room(&mut self, key: &K, now: Instant) {
        // Opportunistically drop a small batch of expired entries at the front.
        let mut checked = 0usize;
        while checked < 16 {
            let Some((seq, front_key)) = self.order.front() else {
                break;
            };
            match self.entries.get(front_key) {
                Some(e) if e.seq == *seq && now.duration_since(e.at) < e.ttl => break,
                Some(e) if e.seq == *seq => {
                    let (_, k) = self.order.pop_front().expect("checked front");
                    self.entries.remove(&k);
                }
                _ => {
                    self.order.pop_front();
                }
            }
            checked += 1;
        }
        if self.entries.contains_key(key) {
            return;
        }
        while self.entries.len() >= self.max {
            let Some((seq, old_key)) = self.order.pop_front() else {
                break;
            };
            if self.entries.get(&old_key).is_some_and(|e| e.seq == seq) {
                self.entries.remove(&old_key);
            }
        }
    }

    /// The entry, also an expired one; it counts as no use.
    pub(crate) fn peek(&self, key: &K) -> Option<&V> {
        self.entries.get(key).map(|e| &e.value)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn put(&mut self, key: K, value: V, ttl: Duration, now: Instant) {
        self.make_room(&key, now);
        let seq = self.bump(&key);
        self.entries.insert(
            key,
            Entry {
                seq,
                at: now,
                ttl,
                value,
            },
        );
        self.compact_if_needed();
    }

    fn remove(&mut self, key: &K) {
        self.entries.remove(key);
    }

    pub(crate) fn retain(&mut self, mut f: impl FnMut(&K, &V) -> bool) {
        self.entries.retain(|k, e| f(k, &e.value));
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }
}

struct EpochLru<K, V> {
    epoch: u64,
    lru: Lru<K, (Instant, V)>,
}

/// Thread-safe bounded LRU+TTL cache with an invalidation epoch (card GW-FEED, backlog PR1-4).
///
/// Every invalidation (`remove`, `retain`, `clear`) increments `epoch` under the map lock.
/// Callers capture `(Instant::now(), cache.epoch())` before issuing an async lookup and store
/// the answer with [`Self::put_checked`]: if an invalidation arrived while the lookup was in
/// flight (or a newer lookup already stored an answer), the stale answer is dropped instead of
/// repopulating the cache. Entry TTLs age from when the lookup started (`asked`).
pub(crate) struct LruTtlMap<K, V> {
    inner: Mutex<EpochLru<K, V>>,
}

impl<K: Hash + Eq + Clone, V: Clone> LruTtlMap<K, V> {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            inner: Mutex::new(EpochLru {
                epoch: 0,
                lru: Lru::new(max),
            }),
        }
    }

    /// Current invalidation epoch to pass to [`Self::put_checked`] when a lookup finishes.
    pub(crate) fn epoch(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).epoch
    }

    pub(crate) fn get(&self, key: &K) -> Option<V> {
        self.get_at(key, Instant::now())
    }

    pub(crate) fn get_at(&self, key: &K, now: Instant) -> Option<V> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .lru
            .get(key, now)
            .map(|(_, v)| v.clone())
    }

    /// Stores `value` only if `epoch` matches the current invalidation epoch and no newer lookup
    /// (`at > asked`) has already populated `key`. The entry's TTL ages from `asked`.
    pub(crate) fn put_checked(
        &self,
        key: K,
        value: V,
        ttl: Duration,
        asked: Instant,
        epoch: u64,
    ) -> bool {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if s.epoch != epoch {
            return false;
        }
        if s.lru.peek(&key).is_some_and(|(at, _)| *at > asked) {
            return false;
        }
        s.lru.put(key, (asked, value), ttl, asked);
        true
    }

    pub(crate) fn put(&self, key: K, value: V, ttl: Duration) {
        self.put_at(key, value, ttl, Instant::now());
    }

    pub(crate) fn put_at(&self, key: K, value: V, ttl: Duration, now: Instant) {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        s.lru.put(key, (now, value), ttl, now);
    }

    pub(crate) fn remove(&self, key: &K) {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        s.epoch = s.epoch.wrapping_add(1);
        s.lru.remove(key);
    }

    pub(crate) fn retain(&self, mut f: impl FnMut(&K, &V) -> bool) {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        s.epoch = s.epoch.wrapping_add(1);
        s.lru.retain(|k, (_, v)| f(k, v));
    }

    pub(crate) fn clear(&self) {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        s.epoch = s.epoch.wrapping_add(1);
        s.lru.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .lru
            .len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_cache_drops_oldest_entries_and_never_empties_at_once() {
        let cache = LruTtlMap::new(4);
        let t0 = Instant::now();
        let ttl = Duration::from_secs(3);

        cache.put_at("hot".to_string(), 1, ttl, t0);
        cache.put_at("c1".to_string(), 2, ttl, t0);
        cache.put_at("c2".to_string(), 3, ttl, t0);
        cache.put_at("c3".to_string(), 4, ttl, t0);
        assert_eq!(cache.len(), 4);

        // Touching the hot entry keeps it newer than the cold entries.
        assert_eq!(cache.get_at(&"hot".to_string(), t0), Some(1));

        // Adding a fifth entry drops only the oldest unused one ("c1"), never the whole map.
        cache.put_at("c4".to_string(), 5, ttl, t0);
        assert_eq!(cache.len(), 4);
        assert_eq!(cache.get_at(&"c1".to_string(), t0), None);
        assert_eq!(cache.get_at(&"hot".to_string(), t0), Some(1));
        assert_eq!(cache.get_at(&"c2".to_string(), t0), Some(3));
        assert_eq!(cache.get_at(&"c3".to_string(), t0), Some(4));
        assert_eq!(cache.get_at(&"c4".to_string(), t0), Some(5));

        // A sustained flood of cold entries never evicts a continuously used hot entry and never
        // empties the cache at once.
        for i in 0..50 {
            assert_eq!(cache.get_at(&"hot".to_string(), t0), Some(1));
            cache.put_at(format!("flood-{i}"), i, ttl, t0);
            assert_eq!(cache.len(), 4);
        }
        assert_eq!(cache.get_at(&"hot".to_string(), t0), Some(1));
    }

    #[test]
    fn expired_entries_are_not_served_and_yield_room_first() {
        let cache = LruTtlMap::new(3);
        let t0 = Instant::now();
        cache.put_at("short", 1, Duration::from_secs(1), t0);
        cache.put_at("long1", 2, Duration::from_secs(5), t0);
        cache.put_at("long2", 3, Duration::from_secs(5), t0);

        let t2 = t0 + Duration::from_secs(2);
        assert_eq!(cache.get_at(&"short", t2), None);
        cache.put_at("new", 4, Duration::from_secs(5), t2);
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get_at(&"long1", t2), Some(2));
        assert_eq!(cache.get_at(&"long2", t2), Some(3));
        assert_eq!(cache.get_at(&"new", t2), Some(4));
    }

    /// Rule 4 (PR1-4): an in-flight lookup started before an invalidation must not write its
    /// stale answer back into the cache after the invalidation arrives.
    #[test]
    fn stale_answer_from_before_invalidation_is_not_stored() {
        let cache = LruTtlMap::new(8);
        let ttl = Duration::from_secs(3);
        let asked_old = Instant::now();
        let epoch_before = cache.epoch();

        // An invalidation arrives while the old lookup is still in flight.
        cache.retain(|_, _| true);
        assert!(!cache.put_checked("k", "old", ttl, asked_old, epoch_before));
        assert_eq!(cache.get(&"k"), None);

        // Even without an invalidation, an older answer never overwrites a newer lookup's answer.
        let epoch_now = cache.epoch();
        let t1 = Instant::now();
        let t2 = t1 + Duration::from_millis(5);
        assert!(cache.put_checked("k", "newer", ttl, t2, epoch_now));
        assert!(!cache.put_checked("k", "older", ttl, t1, epoch_now));
        assert_eq!(cache.get_at(&"k", t2), Some("newer"));

        // An entry ages from `asked`, never longer than TTL.
        let expired = Instant::now() - ttl;
        assert!(cache.put_checked("old", "v", ttl, expired, cache.epoch()));
        assert_eq!(cache.get(&"old"), None);
    }
}
