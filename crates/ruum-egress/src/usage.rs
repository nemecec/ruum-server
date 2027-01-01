//! Byte counters per identity and hour (decision 0006-18: never per visitor), drained by
//! `GET /v1/usage` or given out in confirmed batches (`POST /v1/usage/batches`, card I-8).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use time::OffsetDateTime;

use crate::api::{ByteCounts, UsageBatch, UsageEntry, UsageReport, WorkloadIdentity};
use uuid::Uuid;

/// The most counters between two drains, of all tenants together and the reserves included. The
/// rest counts into `overflow`. A batch that waits for its confirmation holds at most as many
/// again, so the proxy never keeps more than twice this number.
pub const MAX_ENTRIES: usize = 65_536;
/// When this many counters are used, a tenant gets only its first [`RESERVED_ENTRIES`], from the
/// rest of [`MAX_ENTRIES`].
pub const SHARED_ENTRIES: usize = 32_768;
/// The most counters of one tenant between two drains, so one tenant never takes the counters
/// of the others (card I-8).
pub const MAX_TENANT_ENTRIES: usize = 4_096;
/// A tenant gets its first counters also when [`SHARED_ENTRIES`] are used.
pub const RESERVED_ENTRIES: usize = 16;

#[derive(Default, Clone, Copy)]
struct Counts {
    up: u64,
    down: u64,
    tunnels: u64,
    denied: u64,
}

/// The room for counters: in all (a hard ceiling), the part that any tenant may use, per tenant,
/// and what a tenant gets from the rest.
#[derive(Clone, Copy)]
struct Room {
    all: usize,
    shared: usize,
    tenant: usize,
    reserved: usize,
}

pub struct Usage {
    inner: Mutex<Inner>,
    room: Room,
}

impl Default for Usage {
    fn default() -> Self {
        Usage::with_room(Room {
            all: MAX_ENTRIES,
            shared: SHARED_ENTRIES,
            tenant: MAX_TENANT_ENTRIES,
            reserved: RESERVED_ENTRIES,
        })
    }
}

#[derive(Default)]
struct Inner {
    map: HashMap<(WorkloadIdentity, i64), Counts>,
    /// The counters per tenant; no entry for a tenant without one.
    held: HashMap<Uuid, usize>,
    overflow: ByteCounts,
    /// The batch that nobody has confirmed yet.
    pending: Option<UsageBatch>,
}

fn hour_now() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    secs - secs.rem_euclid(3600)
}

impl Usage {
    pub fn new() -> Usage {
        Usage::default()
    }

    fn with_room(room: Room) -> Usage {
        Usage {
            inner: Mutex::default(),
            room,
        }
    }

    fn with(&self, id: &WorkloadIdentity, f: impl FnOnce(Option<&mut Counts>, &mut ByteCounts)) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Inner {
            map,
            held,
            overflow,
            ..
        } = &mut *g;
        let key = (*id, hour_now());
        if !map.contains_key(&key) {
            let mine = held.get(&id.tenant).copied().unwrap_or(0);
            if map.len() >= self.room.all
                || mine >= self.room.tenant
                || (map.len() >= self.room.shared && mine >= self.room.reserved)
            {
                f(None, overflow);
                return;
            }
            held.insert(id.tenant, mine + 1);
        }
        f(Some(map.entry(key).or_default()), overflow);
    }

    pub fn add_bytes(&self, id: &WorkloadIdentity, up: u64, down: u64) {
        self.with(id, |c, overflow| match c {
            Some(c) => {
                c.up = c.up.saturating_add(up);
                c.down = c.down.saturating_add(down);
            }
            None => {
                overflow.bytes_up = overflow.bytes_up.saturating_add(up);
                overflow.bytes_down = overflow.bytes_down.saturating_add(down);
            }
        });
    }

    pub fn add_tunnel(&self, id: &WorkloadIdentity) {
        self.with(id, |c, _| {
            if let Some(c) = c {
                c.tunnels += 1;
            }
        });
    }

    pub fn add_denied(&self, id: &WorkloadIdentity) {
        self.with(id, |c, _| {
            if let Some(c) = c {
                c.denied = c.denied.saturating_add(1);
            }
        });
    }

    /// No counter waits to be taken, and no batch for its confirmation.
    pub fn is_collected(&self) -> bool {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.map.is_empty() && g.pending.is_none() && g.overflow == ByteCounts::default()
    }

    /// Returns every counter and starts again from zero.
    pub fn drain(&self) -> UsageReport {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.drain()
    }

    /// Forgets the pending batch when it is `stored`, and gives the pending batch, or a new one
    /// with every counter since the last. A batch without counters is not kept.
    pub fn next_batch(&self, stored: Option<Uuid>) -> UsageBatch {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(b) = g.pending.take_if(|b| Some(b.id) != stored) {
            g.pending = Some(b.clone());
            return b;
        }
        let batch = UsageBatch {
            id: Uuid::now_v7(),
            made_at: OffsetDateTime::now_utc(),
            report: g.drain(),
        };
        let empty = batch.report == UsageReport::default();
        g.pending = (!empty).then(|| batch.clone());
        batch
    }
}

impl Inner {
    fn drain(&mut self) -> UsageReport {
        self.held.clear();
        let mut entries: Vec<UsageEntry> = std::mem::take(&mut self.map)
            .into_iter()
            .map(|((identity, hour), c)| UsageEntry {
                identity,
                hour: OffsetDateTime::from_unix_timestamp(hour)
                    .unwrap_or(OffsetDateTime::UNIX_EPOCH),
                bytes_up: c.up,
                bytes_down: c.down,
                tunnels: c.tunnels,
                denied: c.denied,
            })
            .collect();
        entries.sort_by_key(|a| (a.hour, a.identity));
        UsageReport {
            entries,
            overflow: std::mem::take(&mut self.overflow),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Environment;

    fn identity(tenant: Uuid) -> WorkloadIdentity {
        WorkloadIdentity {
            tenant,
            app: Uuid::now_v7(),
            deployment: Uuid::now_v7(),
            environment: Environment::Live,
        }
    }

    fn up(b: &UsageBatch) -> u64 {
        b.report.entries.iter().map(|e| e.bytes_up).sum()
    }

    /// A batch stays the same until it is confirmed; newer bytes wait for the next one.
    #[test]
    fn a_batch_comes_again_until_it_is_confirmed() {
        let u = Usage::new();
        let id = identity(Uuid::now_v7());
        assert_eq!(up(&u.next_batch(None)), 0);
        u.add_bytes(&id, 5, 1);
        let first = u.next_batch(None);
        assert_eq!(up(&first), 5);
        u.add_bytes(&id, 7, 0);
        assert_eq!(u.next_batch(None), first, "the answer was lost");
        assert_eq!(u.next_batch(Some(Uuid::now_v7())), first, "another batch");
        let second = u.next_batch(Some(first.id));
        assert_eq!(up(&second), 7);
        // A late confirmation of the first batch confirms nothing.
        assert_eq!(u.next_batch(Some(first.id)), second);
        assert_eq!(up(&u.next_batch(Some(second.id))), 0);
    }

    /// One tenant with many workloads leaves room for the others, also when the counters are
    /// full; what it is over goes to the overflow, never to another tenant.
    #[test]
    fn a_tenant_has_a_share_of_the_counters() {
        let u = Usage::with_room(Room {
            all: 6,
            shared: 3,
            tenant: 3,
            reserved: 2,
        });
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        for _ in 0..4 {
            u.add_bytes(&identity(a), 1, 0);
        }
        for _ in 0..3 {
            u.add_bytes(&identity(b), 10, 0);
        }
        let batch = u.next_batch(None);
        let of = |t| {
            let mine = batch
                .report
                .entries
                .iter()
                .filter(|e| e.identity.tenant == t);
            mine.map(|e| e.bytes_up).sum::<u64>()
        };
        assert_eq!((of(a), of(b)), (3, 20));
        assert_eq!(batch.report.overflow.bytes_up, 11);
        assert_eq!(u.next_batch(None), batch);
        // The next batch has room again.
        u.add_bytes(&identity(a), 1, 0);
        assert_eq!(up(&u.next_batch(Some(batch.id))), 1);
    }

    /// The ceiling holds for any number of tenants (I8-03): what is over it goes to the
    /// overflow, and a refused tenant leaves no entry behind.
    #[test]
    fn the_ceiling_holds_for_any_number_of_tenants() {
        let u = Usage::with_room(Room {
            all: 10,
            shared: 4,
            tenant: 4,
            reserved: 2,
        });
        for _ in 0..1000 {
            u.add_bytes(&identity(Uuid::now_v7()), 1, 0);
        }
        {
            let g = u.inner.lock().unwrap();
            assert_eq!((g.map.len(), g.held.len()), (10, 10));
        }
        let batch = u.next_batch(None);
        assert_eq!((up(&batch), batch.report.overflow.bytes_up), (10, 990));
        const { assert!(RESERVED_ENTRIES < MAX_TENANT_ENTRIES) };
        const { assert!(MAX_TENANT_ENTRIES < SHARED_ENTRIES && SHARED_ENTRIES < MAX_ENTRIES) };
    }
}
