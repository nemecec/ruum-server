//! Requests through the gateway (card I-8). The gateways report, about every 5 seconds, how many
//! requests each live deployment got in a counting slot **so far** (`GatewayMetricSlot`, card
//! W-3c). [`RequestCounts`] keeps the highest report per slot and hour in memory, and the store
//! remembers per slot and hour what it has counted ([`super::store::UsageStore::add_slots`]). It
//! adds only the difference, to the hour in which the core got the report. So a report that
//! comes again, or late, to any replica counts once and in its own hour; and the next report of
//! a slot makes up for a lost one.
//!
//! The automatic rollback reads the same reports with rules of its own (only the current live
//! deployment, frozen watch windows). The meter does not: the requests of a deployment that was
//! just replaced count too (Kimi review of I-8, finding 1).

use super::hour_of;
use super::quota::Quota;
use crate::apps::store::GatewayMetricSlot;
use crate::ids::{NodeId, TenantId};
use std::collections::BTreeMap;
use std::sync::Mutex;
use time::OffsetDateTime;
use uuid::Uuid;

/// One counting slot of one gateway process, and the hour of the report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SlotHour {
    pub deployment: Uuid,
    pub gateway: Uuid,
    pub slot_at: OffsetDateTime,
    pub app: NodeId,
    pub hour: OffsetDateTime,
}

/// The highest count of each slot and hour.
pub type SlotCounts = BTreeMap<SlotHour, i64>;

impl SlotHour {
    /// The same slot, whatever the hour.
    pub(super) fn same_slot(&self, o: &SlotHour) -> bool {
        (self.deployment, self.gateway, self.slot_at) == (o.deployment, o.gateway, o.slot_at)
    }
}

/// How the counters of a slot's hours change when the reports `new` (hour, count) come to the
/// highest counts `known` per hour, which become the new highest ones. An hour has the requests
/// above the highest count of the hours before it. So a report of an earlier hour that comes
/// late takes its part from the later hour (a negative change), and the sum never changes with
/// the order (Kimi review 2 of I-8, finding 2).
pub(super) fn merge(
    known: &mut BTreeMap<OffsetDateTime, i64>,
    new: impl IntoIterator<Item = (OffsetDateTime, i64)>,
) -> BTreeMap<OffsetDateTime, i64> {
    fn parts(counts: &BTreeMap<OffsetDateTime, i64>) -> BTreeMap<OffsetDateTime, i64> {
        let mut top = 0;
        let mut out = BTreeMap::new();
        for (hour, n) in counts {
            out.insert(*hour, (n - top).max(0));
            top = top.max(*n);
        }
        out
    }
    let before = parts(known);
    for (hour, n) in new {
        let v = known.entry(hour).or_insert(0);
        *v = (*v).max(n);
    }
    let mut change = parts(known);
    for (hour, n) in &mut change {
        *n -= before.get(hour).copied().unwrap_or(0);
    }
    change.retain(|_, n| *n != 0);
    change
}

#[derive(Default)]
struct Waiting {
    tenants: BTreeMap<TenantId, SlotCounts>,
    quota: Quota,
}

#[derive(Default)]
pub struct RequestCounts {
    waiting: Mutex<Waiting>,
}

impl RequestCounts {
    fn lock(&self) -> std::sync::MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Keeps a report that the core got at `received_at`. Without room it is left out: the next
    /// report of the slot holds its requests too.
    pub fn observe(&self, slot: &GatewayMetricSlot, received_at: OffsetDateTime) {
        let key = SlotHour {
            deployment: slot.deployment_id,
            gateway: slot.gateway_id,
            slot_at: slot.slot_at,
            app: slot.app_node_id,
            hour: hour_of(received_at),
        };
        let requests = i64::try_from(slot.requests).unwrap_or(i64::MAX);
        self.keep(slot.tenant_id, key, requests);
    }

    pub(super) fn keep(&self, tenant: TenantId, key: SlotHour, requests: i64) {
        let mut w = self.lock();
        if let Some(v) = w.tenants.get_mut(&tenant).and_then(|t| t.get_mut(&key)) {
            *v = (*v).max(requests);
            return;
        }
        if !w.quota.take(tenant, 1) {
            tracing::warn!(target: "ruum::usage", %tenant,
                "too many request counts of a space wait; one is left out");
            return;
        }
        w.tenants.entry(tenant).or_default().insert(key, requests);
    }

    /// Takes everything that waits.
    pub(super) fn take(&self) -> BTreeMap<TenantId, SlotCounts> {
        let mut w = self.lock();
        w.quota.clear();
        std::mem::take(&mut w.tenants)
    }
}
