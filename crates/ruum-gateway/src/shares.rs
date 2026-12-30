//! Live entries of a fixed window, with a cap in all and a share of each tenant.
//!
//! The rate limits of telemetry ([`crate::telemetry`]) and of partner keys ([`crate::partner`])
//! count per key. An entry that still counts is never dropped, because that would start its count
//! again, so a new key waits when no place is free. A tenant has at most its share of the places, so
//! one tenant alone cannot fill them.

use ruum_core::TenantId;
use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

/// A tenant holds at most this part of the places.
pub const TENANT_SHARE_DIVISOR: usize = 8;

/// The share of one tenant of `max` places.
pub(crate) fn tenant_share(max: usize) -> usize {
    (max / TENANT_SHARE_DIVISOR).max(1)
}

/// What an entry knows about its window.
pub(crate) trait Started {
    fn started(&self) -> Instant;
}

/// What one tenant holds.
struct Held {
    n: usize,
    /// The start of its oldest entry at the last look, or of its first one after that.
    oldest: Instant,
}

pub(crate) struct Shares<K, V> {
    max: usize,
    max_of_tenant: usize,
    window: Duration,
    entries: HashMap<(TenantId, K), V>,
    of_tenant: HashMap<TenantId, Held>,
    /// The last look for entries whose window ended, and the start of the oldest that stayed. A
    /// look reads every entry, so refusals share one ([`Shares::look_every`]).
    looked: Option<(Instant, Instant)>,
}

impl<K: Hash + Eq + Copy, V: Started> Shares<K, V> {
    pub(crate) fn new(max: usize, max_of_tenant: usize, window: Duration) -> Self {
        Self {
            max,
            max_of_tenant,
            window,
            entries: HashMap::new(),
            of_tenant: HashMap::new(),
            looked: None,
        }
    }

    /// The least time between two looks: 1 s of a window of a minute.
    fn look_every(&self) -> Duration {
        self.window / 60
    }

    /// What the tenant holds, when that is its whole share.
    fn full_share(&self, tenant: TenantId) -> Option<&Held> {
        self.of_tenant
            .get(&tenant)
            .filter(|h| h.n >= self.max_of_tenant)
    }

    fn full(&self, tenant: TenantId) -> bool {
        self.entries.len() >= self.max || self.full_share(tenant).is_some()
    }

    /// Whether `key` has a place or can get one now. `Err`: no place can be free sooner than this.
    pub(crate) fn room(&mut self, tenant: TenantId, key: K, now: Instant) -> Result<(), Duration> {
        if self.entries.contains_key(&(tenant, key)) || !self.full(tenant) {
            return Ok(());
        }
        if self
            .looked
            .is_none_or(|(at, _)| now.saturating_duration_since(at) >= self.look_every())
        {
            self.drop_ended(now);
            if !self.full(tenant) {
                return Ok(());
            }
        }
        // A full share waits for an entry of its own tenant; an older one of another does not help.
        let oldest = match (self.full_share(tenant), self.looked) {
            (Some(held), _) => held.oldest,
            (None, Some((_, oldest))) => oldest,
            (None, None) => now,
        };
        Err(self
            .window
            .saturating_sub(now.saturating_duration_since(oldest)))
    }

    fn drop_ended(&mut self, now: Instant) {
        let (window, of_tenant) = (self.window, &mut self.of_tenant);
        let mut oldest = now;
        for held in of_tenant.values_mut() {
            held.oldest = now;
        }
        self.entries.retain(|(tenant, _), v| {
            let live = now.saturating_duration_since(v.started()) < window;
            if live {
                oldest = oldest.min(v.started());
            }
            if let Some(held) = of_tenant.get_mut(tenant) {
                if live {
                    held.oldest = held.oldest.min(v.started());
                } else {
                    held.n -= 1;
                    if held.n == 0 {
                        of_tenant.remove(tenant);
                    }
                }
            }
            live
        });
        self.looked = Some((now, oldest));
    }

    pub(crate) fn get_mut(&mut self, tenant: TenantId, key: K) -> Option<&mut V> {
        self.entries.get_mut(&(tenant, key))
    }

    /// The entry of `key`, or a new one. The caller asked for [`Shares::room`] before.
    pub(crate) fn entry(&mut self, tenant: TenantId, key: K, new: impl FnOnce() -> V) -> &mut V {
        let of_tenant = &mut self.of_tenant;
        self.entries.entry((tenant, key)).or_insert_with(|| {
            let v = new();
            let held = of_tenant.entry(tenant).or_insert(Held {
                n: 0,
                oldest: v.started(),
            });
            held.n += 1;
            v
        })
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct At(Instant);
    impl Started for At {
        fn started(&self) -> Instant {
            self.0
        }
    }

    const WINDOW: Duration = Duration::from_secs(60);

    #[test]
    fn a_tenant_has_its_share_and_gets_places_back_when_windows_end() {
        let mut s: Shares<u32, At> = Shares::new(6, 2, WINDOW);
        let (a, b) = (TenantId::new(), TenantId::new());
        let t0 = Instant::now();
        let put = |s: &mut Shares<u32, At>, tenant, key, now| {
            s.room(tenant, key, now).map(|()| {
                s.entry(tenant, key, || At(now));
            })
        };
        assert!(put(&mut s, a, 1, t0).is_ok());
        assert!(put(&mut s, a, 2, t0 + WINDOW / 2).is_ok());
        // Full for this tenant only; what it holds stays, and the wait is that of the oldest.
        let now = t0 + WINDOW / 2;
        assert_eq!(put(&mut s, a, 3, now), Err(WINDOW / 2));
        assert!(put(&mut s, a, 1, now).is_ok());
        assert!(put(&mut s, b, 1, now).is_ok());
        // The place of the ended window is free, the other is not.
        assert!(put(&mut s, a, 3, t0 + WINDOW).is_ok());
        assert!(put(&mut s, a, 4, t0 + WINDOW).is_err());
        assert_eq!(s.of_tenant[&a].n, 2);
    }

    #[test]
    fn a_full_share_waits_for_the_tenants_own_oldest() {
        let mut s: Shares<u32, At> = Shares::new(3, 1, WINDOW);
        let (a, b, c) = (TenantId::new(), TenantId::new(), TenantId::new());
        let t0 = Instant::now();
        let later = t0 + WINDOW / 2;
        s.entry(b, 1, || At(t0));
        s.entry(a, 1, || At(later));
        assert_eq!(s.room(a, 2, later), Err(WINDOW));
        // Also at a refusal that shares the look of another tenant.
        assert_eq!(s.room(b, 2, later), Err(WINDOW / 2));
        // Nobody has a place: the oldest entry of all counts, but not for a full share.
        s.entry(c, 1, || At(later));
        assert_eq!(s.room(TenantId::new(), 1, later), Err(WINDOW / 2));
        assert_eq!(s.room(c, 2, later), Err(WINDOW));
    }

    #[test]
    fn the_cap_in_all_holds_and_the_counts_follow_the_entries() {
        let mut s: Shares<u32, At> = Shares::new(4, 2, WINDOW);
        let t0 = Instant::now();
        let tenants: Vec<_> = (0..3).map(|_| TenantId::new()).collect();
        for tenant in &tenants[..2] {
            for key in 0..2 {
                assert!(s.room(*tenant, key, t0).is_ok());
                s.entry(*tenant, key, || At(t0));
            }
        }
        assert!(s.room(tenants[2], 0, t0).is_err());
        assert!(s.room(tenants[2], 0, t0 + WINDOW).is_ok());
        assert!(s.is_empty());
        assert!(s.of_tenant.is_empty());
    }
}
