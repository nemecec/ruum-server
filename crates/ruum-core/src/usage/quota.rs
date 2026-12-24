//! How much may wait in the memory of a process, per tenant and in all (Kimi review of I-8,
//! finding 6): one tenant never uses up the room of the others.

use crate::ids::TenantId;
use std::collections::HashMap;

/// The room of a buffer. A tenant holds at most `tenant` rows. When all tenants together hold
/// `shared`, a tenant gets only its first `reserved` rows, from the rest of `all`: a few large
/// tenants never take the room that is kept for the small ones. `all` is a hard ceiling,
/// reserves included, whatever the number of tenants (independent Kimi review of I-8, I8-03).
#[derive(Clone, Copy, Debug)]
pub struct Room {
    pub all: usize,
    pub shared: usize,
    pub tenant: usize,
    pub reserved: usize,
}

impl Room {
    /// Hours of a database outage for a space with every app of its plan, and a few hundred
    /// bytes a row.
    pub const DEFAULT: Room = Room {
        all: 200_000,
        shared: 100_000,
        tenant: 20_000,
        reserved: 100,
    };
}

#[derive(Debug)]
pub struct Quota {
    room: Room,
    all: usize,
    held: HashMap<TenantId, usize>,
}

impl Default for Quota {
    fn default() -> Self {
        Self::new(Room::DEFAULT)
    }
}

impl Quota {
    pub fn new(room: Room) -> Self {
        Self {
            room,
            all: 0,
            held: HashMap::new(),
        }
    }

    /// Takes `n` rows for `tenant`; `false` (and nothing taken) when there is no room.
    pub fn take(&mut self, tenant: TenantId, n: usize) -> bool {
        let mine = self.held.get(&tenant).copied().unwrap_or(0) + n;
        let all = self.all + n;
        if n > 0
            && (all > self.room.all
                || mine > self.room.tenant
                || (all > self.room.shared && mine > self.room.reserved))
        {
            return false;
        }
        if n > 0 {
            self.held.insert(tenant, mine);
            self.all = all;
        }
        true
    }

    /// Takes `n` rows whatever the room: for a row that was promised already.
    pub fn take_over(&mut self, tenant: TenantId, n: usize) {
        if n > 0 {
            *self.held.entry(tenant).or_insert(0) += n;
            self.all += n;
        }
    }

    pub fn give_back(&mut self, tenant: TenantId, n: usize) {
        self.all = self.all.saturating_sub(n);
        if let Some(h) = self.held.get_mut(&tenant) {
            *h = h.saturating_sub(n);
            if *h == 0 {
                self.held.remove(&tenant);
            }
        }
    }

    pub fn clear(&mut self) {
        self.all = 0;
        self.held.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_tenant_never_takes_the_room_of_another() {
        let mut q = Quota::new(Room {
            all: 9,
            shared: 6,
            tenant: 4,
            reserved: 2,
        });
        let (a, b, c) = (TenantId::new(), TenantId::new(), TenantId::new());
        assert!(q.take(a, 4));
        assert!(!q.take(a, 1), "a tenant's own share");
        assert!(q.take(b, 2));
        // The shared part is full: b is at its reserve, and c still gets its own.
        assert!(!q.take(b, 1));
        assert!(q.take(c, 2));
        assert!(!q.take(c, 1));
        q.give_back(a, 4);
        assert!(q.take(b, 1));
    }

    /// The ceiling holds for any number of tenants, and a refused one leaves no entry.
    #[test]
    fn the_ceiling_holds_for_any_number_of_tenants() {
        let mut q = Quota::new(Room {
            all: 10,
            shared: 4,
            tenant: 4,
            reserved: 2,
        });
        let taken = (0..1000).filter(|_| q.take(TenantId::new(), 2)).count();
        assert_eq!((taken, q.all, q.held.len()), (5, 10, 5));
        let big = Quota::new(Room::DEFAULT).room;
        assert!(big.reserved < big.tenant && big.tenant < big.shared && big.shared < big.all);
    }
}
