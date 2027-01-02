//! The deliveries of Ruum's own events in memory ([`crate::apps::events::nodes`]).

use super::super::nodes::{NODE_REFILL, NODE_SHARE, NODE_WAITING, NodeReader, NodeStep};
use super::super::resend::Letters;
use super::*;

/// When the changes of a tenant were made, by their place in the journal.
pub(super) type Times = BTreeMap<i64, OffsetDateTime>;

impl Delivery {
    /// A delivery of one of Ruum's own events. It has no event, so it stands for itself.
    pub(super) fn of_place(sub: Uuid, seq: i64, replay: bool, now: OffsetDateTime) -> Self {
        let event = Uuid::now_v7();
        Delivery {
            sub,
            event,
            seq: Some(seq),
            state: Try::new(event, now),
            replay,
            claim: None,
            started: false,
            queued_at: now,
        }
    }
}

impl Rows {
    /// The places of the subscription that a replay sends, in their order.
    pub(super) fn places_to_replay(
        &self,
        sub: Uuid,
        (from, to): (OffsetDateTime, OffsetDateTime),
        times: &Times,
    ) -> Vec<i64> {
        let mut places: BTreeMap<i64, (bool, bool)> = BTreeMap::new();
        for d in self.deliveries.values().filter(|d| d.sub == sub) {
            let Some(seq) = d.seq else { continue };
            if times.get(&seq).is_some_and(|at| (from..=to).contains(at)) {
                let p = places.entry(seq).or_default();
                p.0 |= d.state.state == DeliveryState::Delivered;
                p.1 |= d.state.state.holds_event();
            }
        }
        places.retain(|_, (delivered, open)| *delivered && !*open);
        places.into_keys().collect()
    }

    /// The dead letters of Ruum's own events among `letters`, the oldest changes first: see the store on
    /// Postgres.
    pub(super) fn node_letters(
        &self,
        sub: Uuid,
        letters: &Letters,
        since: Option<OffsetDateTime>,
        times: &Times,
    ) -> Vec<Uuid> {
        let fit = |seq: &i64| since.is_none_or(|s| times.get(seq).is_some_and(|at| *at >= s));
        let mut found: Vec<(i64, Uuid)> = self
            .deliveries
            .iter()
            .filter(|(id, d)| {
                d.sub == sub
                    && d.state.state == DeliveryState::Dead
                    && d.state.last_try.is_some()
                    && letters.ids().is_none_or(|ids| ids.contains(id))
            })
            .filter_map(|(id, d)| Some((d.seq?, *id)))
            .filter(|(seq, _)| fit(seq))
            .collect();
        found.sort_unstable();
        found.into_iter().map(|(_, id)| id).collect()
    }
}

impl MemoryEventStore {
    /// The newest place in the journal of the tenant.
    pub(super) fn latest(&self, tenant: TenantId) -> i64 {
        let entries = self.journal.as_ref().map(|j| j.entries(tenant));
        entries.and_then(|e| Some(e.last()?.seq)).unwrap_or(0)
    }

    pub(super) fn times(&self, tenant: TenantId) -> Times {
        let entries = self.journal.as_ref().map(|j| j.entries(tenant));
        let entries = entries.into_iter().flatten();
        entries.map(|e| (e.seq, e.at)).collect()
    }

    pub(super) fn readers_of(&self, tenant: TenantId) -> Vec<NodeReader> {
        let latest = self.latest(tenant);
        let all = self.lock();
        let subs = all.get(&tenant).into_iter().flat_map(|r| r.subs.iter());
        subs.filter(|(_, s)| {
            matches!(s.wanted.source, EventSource::Node(_))
                && s.ended_at.is_none()
                && s.waiting <= NODE_REFILL
                && s.last_seq != latest
        })
        .map(|(id, s)| NodeReader {
            subscription: *id,
            app: s.app,
            topic: s.wanted.topic.clone(),
            target: s.wanted.source.target(),
            last_seq: s.last_seq,
        })
        .collect()
    }

    pub(super) fn tenants_to_read(&self, after: Option<TenantId>, limit: u32) -> Vec<TenantId> {
        let tenants: Vec<TenantId> = self.lock().keys().copied().collect();
        let tenants = tenants.into_iter().filter(|t| after.is_none_or(|a| *t > a));
        tenants
            .filter(|t| !self.readers_of(*t).is_empty())
            .take(limit as usize)
            .collect()
    }

    pub(super) fn move_on(&self, tenant: TenantId, step: &NodeStep, limits: &EventLimits) -> bool {
        let mut all = self.lock();
        let most = limits.bytes(all.values().map(Rows::stored).sum()) / NODE_SHARE / ROW_BYTES;
        let now = crate::now();
        let Some(rows) = all.get_mut(&tenant) else {
            return false;
        };
        let waiting = match rows.subs.get(&step.subscription) {
            Some(s)
                if s.ended_at.is_none()
                    && s.last_seq == step.from
                    && matches!(s.wanted.source, EventSource::Node(_)) =>
            {
                s.waiting
            }
            _ => return false,
        };
        let mut room = NODE_WAITING.saturating_sub(waiting) as usize;
        let n = step.places.len().min(room);
        if n > 0 {
            let of_nodes = |d: &&Delivery| d.seq.is_some();
            let stored = rows.deliveries.values().filter(of_nodes).count() as i64;
            let over = (stored + n as i64 - most).clamp(0, 2 * n as i64) as usize;
            let mut old: Vec<(Option<OffsetDateTime>, Uuid)> = rows
                .deliveries
                .iter()
                .filter(|(_, d)| d.seq.is_some() && d.state.state == DeliveryState::Delivered)
                .map(|(id, d)| (d.state.finished_at, *id))
                .collect();
            old.sort_unstable();
            old.truncate(over);
            for (_, id) in &old {
                rows.deliveries.remove(id);
            }
            room = room.min((most - stored + old.len() as i64).clamp(0, n as i64) as usize);
        }
        let (places, to) = step.fitted(room);
        for seq in places {
            let d = Delivery::of_place(step.subscription, *seq, false, now);
            rows.deliveries.insert(Uuid::now_v7(), d);
        }
        if let Some(s) = rows.subs.get_mut(&step.subscription) {
            s.waiting += places.len() as u32;
            s.last_seq = to;
        }
        to != step.from
    }

    pub(super) fn target_of(
        &self,
        tenant: TenantId,
        app: NodeId,
        subscription: Uuid,
    ) -> Option<NodeId> {
        let all = self.lock();
        let s = all.get(&tenant)?.subs.get(&subscription)?;
        match s.wanted.source {
            EventSource::Node(target) if s.app == app => Some(target),
            _ => None,
        }
    }
}
