//! The in-memory [`UsageStore`]: for tests and a server without a database.

use super::Meter;
use super::requests::{SlotCounts, merge};
use super::runtime::RunUse;
use super::store::{
    BATCH_MEMORY, Batch, Counter, EventRow, Payer, RUN_MEMORY, SLOT_MEMORY, SNAPSHOT_LEASE,
    SpaceLock, StorageClaim, Suspension, Totals, UsageStore,
};
use crate::error::Result;
use crate::ids::{NodeId, TenantId};
use crate::runtime::InstanceId;
use async_trait::async_trait;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

#[derive(Default)]
struct Inner {
    hours: BTreeMap<(TenantId, Counter), i64>,
    events: Vec<(TenantId, EventRow)>,
    batches: HashMap<(TenantId, Uuid), OffsetDateTime>,
    storage: BTreeMap<(TenantId, Date), Day>,
    suspended: BTreeSet<Suspension>,
    /// The highest count per hour of each gateway slot: tenant, deployment, gateway, slot.
    slots: HashMap<(TenantId, Uuid, Uuid, OffsetDateTime), BTreeMap<OffsetDateTime, i64>>,
    /// The seconds counted of each run, and its last record.
    runs: HashMap<(TenantId, InstanceId, OffsetDateTime), (i64, OffsetDateTime)>,
}

struct Day {
    claim: Uuid,
    claimed_at: OffsetDateTime,
    bytes: Option<i64>,
}

#[derive(Default)]
pub struct MemoryUsageStore {
    inner: Mutex<Inner>,
    /// One lock for every space: this store lives in one process.
    space: Arc<tokio::sync::Mutex<()>>,
}

impl MemoryUsageStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[async_trait]
impl UsageStore for MemoryUsageStore {
    async fn apply(&self, batch: &Batch) -> Result<bool> {
        let mut inner = self.lock();
        if inner.batches.contains_key(&(batch.tenant, batch.id)) {
            return Ok(false);
        }
        inner.batches.insert((batch.tenant, batch.id), crate::now());
        for (c, q) in &batch.counters {
            let v = inner.hours.entry((batch.tenant, *c)).or_insert(0);
            *v = v.saturating_add(*q);
        }
        inner
            .events
            .extend(batch.events.iter().map(|e| (batch.tenant, *e)));
        Ok(true)
    }

    async fn totals(
        &self,
        tenant: TenantId,
        from: OffsetDateTime,
        to: OffsetDateTime,
    ) -> Result<Totals> {
        let mut t = Totals::default();
        for (c, q) in self.counters(tenant, from, to).await? {
            t.add(c.meter, q);
        }
        Ok(t)
    }

    async fn counters(
        &self,
        tenant: TenantId,
        from: OffsetDateTime,
        to: OffsetDateTime,
    ) -> Result<Vec<(Counter, i64)>> {
        Ok(self
            .lock()
            .hours
            .iter()
            .filter(|((t, c), _)| *t == tenant && c.hour >= from && c.hour < to)
            .map(|((_, c), q)| (*c, *q))
            .collect())
    }

    async fn events(&self, tenant: TenantId, app: NodeId, limit: u32) -> Result<Vec<EventRow>> {
        let mut out: Vec<EventRow> = self
            .lock()
            .events
            .iter()
            .filter(|(t, e)| *t == tenant && e.app == app)
            .map(|(_, e)| *e)
            .collect();
        out.sort_by_key(|e| std::cmp::Reverse((e.at, e.id)));
        out.truncate(limit as usize);
        Ok(out)
    }

    async fn all_totals(
        &self,
        from: OffsetDateTime,
        to: OffsetDateTime,
    ) -> Result<BTreeMap<TenantId, Totals>> {
        let mut out: BTreeMap<TenantId, Totals> = BTreeMap::new();
        for ((t, c), q) in &self.lock().hours {
            if c.hour >= from && c.hour < to {
                out.entry(*t).or_default().add(c.meter, *q);
            }
        }
        Ok(out)
    }

    async fn add_slots(&self, tenant: TenantId, slots: &SlotCounts) -> Result<()> {
        let mut inner = self.lock();
        for (k, requests) in slots {
            let slot = (tenant, k.deployment, k.gateway, k.slot_at);
            let known = inner.slots.entry(slot).or_default();
            for (hour, change) in merge(known, [(k.hour, *requests)]) {
                let c = Counter {
                    hour,
                    app: k.app,
                    meter: Meter::Requests,
                    payer: Payer::App,
                };
                let v = inner.hours.entry((tenant, c)).or_insert(0);
                *v = v.saturating_add(change).max(0);
            }
        }
        Ok(())
    }

    async fn add_runs(&self, tenant: TenantId, runs: &[RunUse]) -> Result<()> {
        let mut inner = self.lock();
        let mut added = BTreeMap::new();
        for r in runs {
            let key = (tenant, r.instance, r.started);
            let (counted, last) = inner.runs.entry(key).or_insert((0, r.so_far.until));
            r.count_after(*counted, &mut added);
            *counted = (*counted).max(r.so_far.seconds);
            *last = (*last).max(r.so_far.until);
        }
        for (c, q) in added {
            let v = inner.hours.entry((tenant, c)).or_insert(0);
            *v = v.saturating_add(q);
        }
        Ok(())
    }

    async fn claim_storage_day(
        &self,
        tenant: TenantId,
        day: Date,
        now: OffsetDateTime,
    ) -> Result<StorageClaim> {
        let mut inner = self.lock();
        let day = (tenant, day);
        match inner.storage.get(&day) {
            Some(d) if d.bytes.is_some() => return Ok(StorageClaim::Done),
            Some(d) if d.claimed_at > now - SNAPSHOT_LEASE => return Ok(StorageClaim::Held),
            _ => {}
        }
        let claim = Uuid::now_v7();
        let d = Day {
            claim,
            claimed_at: now,
            bytes: None,
        };
        inner.storage.insert(day, d);
        Ok(StorageClaim::Mine(claim))
    }

    async fn put_storage_day(
        &self,
        tenant: TenantId,
        day: Date,
        claim: Uuid,
        bytes: i64,
    ) -> Result<bool> {
        match self.lock().storage.get_mut(&(tenant, day)) {
            Some(d) if d.claim == claim && d.bytes.is_none() => {
                d.bytes = Some(bytes.max(0));
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn storage_bytes(&self, tenant: TenantId) -> Result<Option<i64>> {
        Ok(self
            .lock()
            .storage
            .iter()
            .rev()
            .filter(|((t, _), _)| *t == tenant)
            .find_map(|(_, d)| d.bytes))
    }

    async fn lock_space(&self, _tenant: TenantId) -> Result<SpaceLock> {
        Ok(Box::new(self.space.clone().lock_owned().await))
    }

    async fn suspensions(&self) -> Result<Vec<Suspension>> {
        Ok(self.lock().suspended.iter().copied().collect())
    }

    async fn add_suspension(&self, s: Suspension) -> Result<()> {
        self.lock().suspended.insert(s);
        Ok(())
    }

    async fn remove_suspension(&self, s: Suspension) -> Result<()> {
        self.lock().suspended.remove(&s);
        Ok(())
    }

    async fn prune(&self, now: OffsetDateTime) -> Result<u64> {
        let mut inner = self.lock();
        let n = inner.batches.len() + inner.slots.len() + inner.runs.len();
        inner.batches.retain(|_, at| *at >= now - BATCH_MEMORY);
        inner
            .slots
            .retain(|(_, _, _, at), _| *at >= now - SLOT_MEMORY);
        inner.runs.retain(|_, (_, last)| *last >= now - RUN_MEMORY);
        Ok((n - inner.batches.len() - inner.slots.len() - inner.runs.len()) as u64)
    }
}
