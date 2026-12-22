//! Byte counters per identity and hour (decision 0006-18: never per visitor), drained by
//! `GET /v1/usage` or given out in confirmed batches (`POST /v1/usage/batches`, card I-8).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use time::OffsetDateTime;

use crate::api::{ByteCounts, UsageBatch, UsageEntry, UsageReport, WorkloadIdentity};
use uuid::Uuid;

/// The counters between two drains, before the reserves: when they are used, a tenant gets only
/// its first [`RESERVED_ENTRIES`], on top of this number. The rest counts into `overflow`.
pub const MAX_ENTRIES: usize = 65_536;
/// The most counters of one tenant between two drains, so one tenant never takes the counters
/// of the others (card I-8).
pub const MAX_TENANT_ENTRIES: usize = 4_096;
/// A tenant gets its first counters also when [`MAX_ENTRIES`] is reached.
pub const RESERVED_ENTRIES: usize = 16;

#[derive(Default, Clone, Copy)]
struct Counts {
    up: u64,
    down: u64,
    tunnels: u64,
    denied: u64,
}

/// The room for counters: in all, per tenant, and what a tenant gets in any case.
#[derive(Clone, Copy)]
struct Room {
    all: usize,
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
            tenant: MAX_TENANT_ENTRIES,
            reserved: RESERVED_ENTRIES,
        })
    }
}

#[derive(Default)]
struct Inner {
    map: HashMap<(WorkloadIdentity, i64), Counts>,
    /// The counters per tenant.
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
            let mine = held.entry(id.tenant).or_default();
            if *mine >= self.room.tenant
                || (map.len() >= self.room.all && *mine >= self.room.reserved)
            {
                f(None, overflow);
                return;
            }
            *mine += 1;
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
        self.add_denied_many(id, 1);
    }

    /// Counts `n` refused requests at once (connections refused over the rate, counted in the
    /// limit state and added here with their log line).
    pub fn add_denied_many(&self, id: &WorkloadIdentity, n: u64) {
        self.with(id, |c, _| {
            if let Some(c) = c {
                c.denied = c.denied.saturating_add(n);
            }
        });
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
            all: 3,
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
}
