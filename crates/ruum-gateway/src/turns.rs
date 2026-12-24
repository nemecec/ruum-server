//! Turns: how much work runs at once for one key and in all, with a queue that a request waits in
//! for a bounded time (the admissions of report requests, card REPORT-LIM, and the lookups of one
//! source, card GATEWAY-LOAD).

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// The turns in progress in this replica: in all at most `at_once`, and per key (a tenant, a
/// source) a semaphore of each key that has one in
/// progress or waiting, with the number of its turns that use it. A key's entry goes when
/// that number falls to zero (counted under the lock, so two last turns that end at once never
/// both keep it; Kimi re-check of REPORT-LIM, finding 2): the map holds only keys with
/// requests in progress or waiting.
pub(crate) struct InFlight<K: Copy + Eq + Hash> {
    all: Arc<tokio::sync::Semaphore>,
    keys: Mutex<HashMap<K, KeyTurns>>,
}

/// The turns of one key in [`InFlight`].
struct KeyTurns {
    semaphore: Arc<tokio::sync::Semaphore>,
    /// The turns that hold or wait for a permit of `semaphore`.
    users: usize,
}

/// A turn of a key in [`InFlight`]; its end lets the next one in. It holds a permit of its
/// key and one of all turns.
pub(crate) struct Turn<'a, K: Copy + Eq + Hash> {
    of: &'a InFlight<K>,
    key: K,
    permits: Vec<tokio::sync::OwnedSemaphorePermit>,
}

impl<K: Copy + Eq + Hash> InFlight<K> {
    pub(crate) fn new(at_once: usize) -> Self {
        InFlight {
            all: Arc::new(tokio::sync::Semaphore::new(at_once.max(1))),
            keys: Mutex::default(),
        }
    }

    fn map(&self) -> MutexGuard<'_, HashMap<K, KeyTurns>> {
        self.keys.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A turn of `key` when fewer than `per_key` of its turns (and fewer than the
    /// replica's `at_once` of all turns) are in progress, after a wait of at most `wait`;
    /// `None` when no turn came. The key's own permit comes first, so one key waits for
    /// the replica's permits with at most `per_key` of its requests: each key has a
    /// place in the (first come, first served) queue of all turns.
    pub(crate) async fn turn(&self, key: K, per_key: usize, wait: Duration) -> Option<Turn<'_, K>> {
        let deadline = tokio::time::Instant::now() + wait;
        let semaphore = {
            let mut map = self.map();
            let entry = map.entry(key).or_insert_with(|| KeyTurns {
                semaphore: Arc::new(tokio::sync::Semaphore::new(per_key.max(1))),
                users: 0,
            });
            entry.users += 1;
            entry.semaphore.clone()
        };
        // From here on a drop of `turn` (a timeout, or the request's cancellation) counts the
        // key's use down again.
        let mut turn = Turn {
            of: self,
            key,
            permits: Vec::with_capacity(2),
        };
        let own = tokio::time::timeout_at(deadline, semaphore.acquire_owned())
            .await
            .ok()?
            .ok()?;
        turn.permits.push(own);
        let all = tokio::time::timeout_at(deadline, self.all.clone().acquire_owned())
            .await
            .ok()?
            .ok()?;
        turn.permits.push(all);
        Some(turn)
    }

    /// The keys with an entry (tests).
    #[cfg(test)]
    pub(crate) fn keys(&self) -> usize {
        self.map().len()
    }
}

impl<K: Copy + Eq + Hash> Drop for Turn<'_, K> {
    fn drop(&mut self) {
        self.permits.clear();
        let mut map = self.of.map();
        if let Some(entry) = map.get_mut(&self.key) {
            entry.users = entry.users.saturating_sub(1);
            if entry.users == 0 {
                map.remove(&self.key);
            }
        }
    }
}
