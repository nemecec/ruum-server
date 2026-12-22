//! The places of the launches in work (card SANDBOX-2, RUNTIME-3 and its independent Kimi review,
//! finding 1). A launch runs in a task of its own and can wait long on a slow API server or
//! ledger, so the number of launches at once is bounded: for all, for each tenant, for the
//! requests whose tenant is not known yet, and for each address. So one tenant's launches that
//! hang never take the places of another tenant.

use ruum_core::ids::TenantId;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

/// The most launches in work from one address, which is one pod's. Its supervisor makes one at
/// a time, and asks again while an earlier one still ends its work.
const PER_ADDRESS: usize = 4;

/// The bounds and the places taken.
pub(super) struct LaunchPlaces {
    all: usize,
    tenant: usize,
    unknown: usize,
    taken: Mutex<Taken>,
}

#[derive(Default)]
struct Taken {
    all: usize,
    /// `None`: the launches whose tenant is not known yet.
    shares: HashMap<Option<TenantId>, usize>,
    addresses: HashMap<IpAddr, usize>,
}

fn give_back<K: std::hash::Hash + Eq>(m: &mut HashMap<K, usize>, k: &K) {
    if let Some(n) = m.get_mut(k) {
        *n -= 1;
        if *n == 0 {
            m.remove(k);
        }
    }
}

impl LaunchPlaces {
    pub(super) fn new(all: usize, tenant: usize, unknown: usize) -> Arc<Self> {
        Arc::new(Self {
            all,
            tenant,
            unknown,
            taken: Mutex::new(Taken::default()),
        })
    }

    /// A place for a launch from `peer`; `None` when all places or those of the address are
    /// taken. It counts to a share only after [`Place::charge`], which comes before the first
    /// wait of the launch.
    pub(super) fn take(self: &Arc<Self>, peer: IpAddr) -> Option<Place> {
        let mut t = self.taken.lock().expect("launch places lock");
        if t.all >= self.all || t.addresses.get(&peer).is_some_and(|n| *n >= PER_ADDRESS) {
            return None;
        }
        t.all += 1;
        *t.addresses.entry(peer).or_insert(0) += 1;
        Some(Place {
            places: self.clone(),
            peer,
            share: None,
        })
    }
}

/// One launch in work; its place is free again when this is dropped.
pub(super) struct Place {
    places: Arc<LaunchPlaces>,
    peer: IpAddr,
    share: Option<Option<TenantId>>,
}

impl Place {
    /// Counts the launch to the share of `tenant` (`None`: not known yet), and no longer to the
    /// share before. `false` when that share is full; then nothing changes.
    pub(super) fn charge(&mut self, tenant: Option<TenantId>) -> bool {
        if self.share == Some(tenant) {
            return true;
        }
        let max = match tenant {
            Some(_) => self.places.tenant,
            None => self.places.unknown,
        };
        let mut t = self.places.taken.lock().expect("launch places lock");
        if t.shares.get(&tenant).copied().unwrap_or(0) >= max {
            return false;
        }
        *t.shares.entry(tenant).or_insert(0) += 1;
        if let Some(before) = self.share.replace(tenant) {
            give_back(&mut t.shares, &before);
        }
        true
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut t = self.places.taken.lock().expect("launch places lock");
        t.all -= 1;
        give_back(&mut t.addresses, &self.peer);
        if let Some(share) = self.share {
            give_back(&mut t.shares, &share);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(n: u8) -> IpAddr {
        [10, 0, 0, n].into()
    }

    #[test]
    fn each_share_has_its_own_bound_and_every_place_comes_back() {
        let p = LaunchPlaces::new(6, 2, 1);
        let (a, b) = (Some(TenantId::new()), Some(TenantId::new()));
        let mut held: Vec<Place> = (1..=4).map(|n| p.take(ip(n)).unwrap()).collect();
        assert!(held[0].charge(a) && held[1].charge(a));
        assert!(held[0].charge(a), "its own share again");
        assert!(!held[2].charge(a), "past the tenant's share");
        assert!(held[2].charge(b), "another tenant");
        // Not known yet: one place, free again once the tenant is known.
        assert!(held[3].charge(None));
        let mut next = p.take(ip(5)).unwrap();
        assert!(!next.charge(None));
        assert!(held[3].charge(b));
        assert!(next.charge(None));
        let last = p.take(ip(6)).unwrap();
        assert!(p.take(ip(7)).is_none(), "past the bound of all");
        drop((held, next, last));
        let t = p.taken.lock().unwrap();
        assert!(t.all == 0 && t.shares.is_empty() && t.addresses.is_empty());
    }

    #[test]
    fn one_address_has_few_places() {
        let p = LaunchPlaces::new(100, 100, 100);
        let held: Vec<Place> = (0..PER_ADDRESS).map(|_| p.take(ip(1)).unwrap()).collect();
        assert!(p.take(ip(1)).is_none());
        assert!(p.take(ip(2)).is_some());
        drop(held);
        assert!(p.take(ip(1)).is_some());
    }
}
