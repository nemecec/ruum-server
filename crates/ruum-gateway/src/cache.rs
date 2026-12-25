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
use std::sync::{Mutex, MutexGuard};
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

/// Which answers a change makes wrong.
type Rule<K, V> = Box<dyn Fn(&K, &V) -> bool + Send>;

/// The most changes that a map remembers for the questions that are on their way. The feed of
/// changes adds at most five in a second.
const MAX_RULES: usize = 256;
/// How long it remembers one. No question takes longer.
const RULE_AGE: Duration = Duration::from_secs(60);

struct State<K, V> {
    /// Counts the changes.
    epoch: u64,
    /// The last changes: the epoch that each began, when, and what it dropped.
    rules: VecDeque<(u64, Instant, Rule<K, V>)>,
    /// The changes up to this epoch are forgotten.
    forgotten: u64,
    lru: Lru<K, (Instant, V)>,
}

impl<K, V> State<K, V> {
    fn remember(&mut self, rule: Rule<K, V>) {
        let now = Instant::now();
        self.epoch += 1;
        self.rules.push_back((self.epoch, now, rule));
        while self.rules.len() > MAX_RULES
            || self
                .rules
                .front()
                .is_some_and(|(_, at, _)| now.duration_since(*at) > RULE_AGE)
        {
            let (epoch, ..) = self.rules.pop_front().expect("not empty");
            self.forgotten = epoch;
        }
    }

    /// Whether a change after `epoch` makes this answer wrong.
    fn is_outdated(&self, key: &K, value: &V, epoch: u64) -> bool {
        epoch < self.forgotten
            || self
                .rules
                .iter()
                .rev()
                .take_while(|(e, ..)| *e > epoch)
                .any(|(_, _, rule)| rule(key, value))
    }
}

/// Thread-safe bounded LRU+TTL cache that a change can also reach while a question is on its way
/// (card GW-FEED, backlog PR1-4).
///
/// A caller takes `(Instant::now(), cache.epoch())` before it asks and stores the answer with
/// [`Self::put_checked`]. When a change came in the meantime and concerns this answer, the answer
/// is from before the change and is not kept. The changes of other tenants do not matter: with
/// one counter for the whole map, a tenant that writes all the time would keep the cache of
/// every tenant empty. The time of an entry counts from the question.
pub(crate) struct LruTtlMap<K, V> {
    inner: Mutex<State<K, V>>,
}

impl<K: Hash + Eq + Clone + Send + 'static, V: Clone + 'static> LruTtlMap<K, V> {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            inner: Mutex::new(State {
                epoch: 0,
                rules: VecDeque::new(),
                forgotten: 0,
                lru: Lru::new(max),
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, State<K, V>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Take it before a question, for [`Self::put_checked`].
    pub(crate) fn epoch(&self) -> u64 {
        self.state().epoch
    }

    pub(crate) fn get(&self, key: &K) -> Option<V> {
        self.get_at(key, Instant::now())
    }

    pub(crate) fn get_at(&self, key: &K, now: Instant) -> Option<V> {
        self.state().lru.get(key, now).map(|(_, v)| v.clone())
    }

    /// Keeps the answer to a question asked at `asked`, unless a change after `epoch` makes it
    /// wrong or a later question has its answer already.
    pub(crate) fn put_checked(
        &self,
        key: K,
        value: V,
        ttl: Duration,
        asked: Instant,
        epoch: u64,
    ) -> bool {
        let mut s = self.state();
        if s.is_outdated(&key, &value, epoch) {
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
        let mut s = self.state();
        s.lru.put(key, (now, value), ttl, now);
    }

    pub(crate) fn remove(&self, key: &K) {
        let mut s = self.state();
        s.lru.remove(key);
        let key = key.clone();
        s.remember(Box::new(move |k, _| *k == key));
    }

    /// Drops the answers that `wrong` names, now and those on their way.
    pub(crate) fn drop_where(&self, wrong: impl Fn(&K, &V) -> bool + Send + 'static) {
        let mut s = self.state();
        s.lru.retain(|k, (_, v)| !wrong(k, v));
        s.remember(Box::new(wrong));
    }

    pub(crate) fn clear(&self) {
        let mut s = self.state();
        s.lru.clear();
        s.epoch += 1;
        s.forgotten = s.epoch;
        s.rules.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.state().lru.len()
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

    /// An answer from before a change that concerns it is not kept (PR1-4).
    #[test]
    fn stale_answer_from_before_invalidation_is_not_stored() {
        let cache = LruTtlMap::new(8);
        let ttl = Duration::from_secs(3);
        let asked_old = Instant::now();
        let epoch_before = cache.epoch();

        // A change arrives while the old lookup is still on its way.
        cache.drop_where(|k, _| *k == "k");
        assert!(!cache.put_checked("k", "old", ttl, asked_old, epoch_before));
        assert_eq!(cache.get(&"k"), None);
        // One more change does not hide the first one.
        cache.remove(&"other");
        assert!(!cache.put_checked("k", "old", ttl, asked_old, epoch_before));
        // The change of the value counts too, and a cleared map keeps nothing from before.
        cache.drop_where(|_, v| *v == "bad");
        assert!(!cache.put_checked("j", "bad", ttl, asked_old, epoch_before));
        assert!(cache.put_checked("j", "good", ttl, asked_old, epoch_before));
        cache.clear();
        assert!(!cache.put_checked("j", "good", ttl, asked_old, epoch_before));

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

    /// Card GW-FEED, point 6: a tenant that changes something all the time does not keep the
    /// answers of others out of the cache.
    #[test]
    fn the_changes_of_one_tenant_do_not_drop_the_answers_of_another() {
        let cache = LruTtlMap::new(8);
        let ttl = Duration::from_secs(3);
        for i in 0..1000 {
            let (asked, epoch) = (Instant::now(), cache.epoch());
            cache.drop_where(|(tenant, _), _| *tenant == "busy");
            assert!(cache.put_checked(("quiet", i), "answer", ttl, asked, epoch));
            assert!(!cache.put_checked(("busy", i), "answer", ttl, asked, epoch));
        }
        assert!(cache.state().rules.len() <= MAX_RULES);
    }

    /// A question that is on its way for longer than the changes are remembered is not kept.
    #[test]
    fn a_question_from_before_the_remembered_changes_is_not_kept() {
        let cache = LruTtlMap::new(8);
        let (asked, epoch) = (Instant::now(), cache.epoch());
        for _ in 0..MAX_RULES {
            cache.drop_where(|_: &&str, _: &i32| false);
        }
        assert!(cache.put_checked("k", 1, Duration::from_secs(3), asked, epoch));
        cache.drop_where(|_, _| false);
        assert!(!cache.put_checked("j", 1, Duration::from_secs(3), asked, epoch));
    }
}
