//! The in-memory [`EventStore`] (one process): tests and a server without a database. One lock holds
//! all rows, so each call is one transaction. A call looks at all rows, whatever its limit: this
//! store is for few rows.

mod resend;

use super::*;
use crate::journal::memory::MemoryJournal;
use std::collections::{BTreeMap, HashSet};
use std::sync::{Mutex, MutexGuard};

struct Sub {
    app: NodeId,
    wanted: WantedSubscription,
    ended_at: Option<OffsetDateTime>,
    active_since: OffsetDateTime,
    created_at: OffsetDateTime,
    waiting: u32,
    health: Health,
    /// When its last try ended.
    served_at: Option<OffsetDateTime>,
}

struct Event {
    row: StoredEvent,
    emptied: bool,
    key_hash: Option<[u8; 32]>,
    content_hash: [u8; 32],
    subscribers: u32,
}

struct Delivery {
    sub: Uuid,
    event: Uuid,
    state: Try,
    replay: bool,
    claim: Option<(Uuid, OffsetDateTime)>,
    started: bool,
    queued_at: OffsetDateTime,
}

type Window = (OffsetDateTime, u32);

#[derive(Default)]
struct Rows {
    subs: BTreeMap<Uuid, Sub>,
    events: BTreeMap<Uuid, Event>,
    deliveries: BTreeMap<Uuid, Delivery>,
    window: Option<Window>,
    rates: BTreeMap<NodeId, Window>,
    /// What the people of a receiving app send again.
    resends: BTreeMap<NodeId, Window>,
    erased: BTreeMap<UserId, OffsetDateTime>,
    /// The purged apps: this store cannot ask whether an app exists.
    purged: HashSet<NodeId>,
}

impl Rows {
    fn stored(&self) -> i64 {
        let content: usize = self.events.values().map(|e| e.row.content.len()).sum();
        let rows = self.events.len() + self.deliveries.len();
        content as i64 + ROW_BYTES * rows as i64
    }

    /// Whether a waiting, leased or dead delivery needs the event.
    fn is_open(&self, event: Uuid) -> bool {
        self.deliveries
            .values()
            .any(|d| d.event == event && d.state.state.holds_event())
    }

    /// The settled events, the oldest first.
    fn settled(&self) -> Vec<Uuid> {
        let mut ids: Vec<Uuid> = self
            .events
            .iter()
            .filter(|(id, _)| !self.is_open(**id))
            .map(|(id, _)| *id)
            .collect();
        ids.sort_by_key(|id| (self.events[id].row.published_at, *id));
        ids
    }

    fn remove_deliveries_of(&mut self, event: Uuid) {
        self.deliveries.retain(|_, d| d.event != event);
    }

    /// Removes settled events with their deliveries; of one whose idempotency key is still needed (`true`)
    /// only the content and the deliveries.
    fn make_room(&mut self, gone: Vec<(Uuid, bool)>) {
        for (id, keep) in gone {
            self.remove_deliveries_of(id);
            if !keep {
                self.events.remove(&id);
            } else if let Some(old) = self.events.get_mut(&id) {
                old.row.content = Vec::new();
                old.emptied = true;
            }
        }
    }

    fn leased(&self) -> u32 {
        let leased = |d: &&Delivery| d.state.state == DeliveryState::Leased;
        self.deliveries.values().filter(leased).count() as u32
    }

    /// The delivery that a claim of the subscription takes now.
    fn due(&self, sub: Uuid, now: OffsetDateTime) -> Option<Uuid> {
        let s = self.subs.get(&sub)?;
        if s.ended_at.is_some() || s.health.until.is_some_and(|u| u > now) {
            return None;
        }
        let mine = || self.deliveries.iter().filter(|(_, d)| d.sub == sub);
        if mine().any(|(_, d)| d.state.state == DeliveryState::Leased) {
            return None;
        }
        let waiting = mine().filter(|(_, d)| d.state.state == DeliveryState::Waiting);
        if s.health.pauses > 0 {
            waiting
                .min_by_key(|(id, d)| (d.state.last_try, d.queued_at, **id))
                .map(|(id, _)| *id)
        } else {
            waiting
                .filter(|(_, d)| d.state.next_try <= now)
                .min_by_key(|(id, d)| (d.state.next_try, **id))
                .map(|(id, _)| *id)
        }
    }

    /// Whether the binding of the delivery's subscription has the scope of its event.
    fn scope_held(&self, delivery: Uuid) -> bool {
        self.deliveries.get(&delivery).is_some_and(|d| {
            let scope = self.events.get(&d.event).map(|e| &e.row.scope);
            let sub = self.subs.get(&d.sub);
            scope
                .zip(sub)
                .is_some_and(|(scope, s)| s.wanted.source.scopes().contains(scope))
        })
    }

    /// Ends the lease of a delivery. Whether the outcome paused the subscription.
    fn end(&mut self, id: Uuid, outcome: Outcome, now: OffsetDateTime) -> bool {
        let Some(d) = self.deliveries.get_mut(&id) else {
            return false;
        };
        let Some(s) = self.subs.get_mut(&d.sub) else {
            return false;
        };
        (d.claim, d.started) = (None, false);
        s.served_at = Some(now);
        let paused = settle(&mut s.health, &mut d.state, outcome, now, rand::random());
        if d.state.state != DeliveryState::Waiting {
            s.waiting -= 1;
        }
        paused
    }
}

/// The in-memory [`EventStore`].
#[derive(Default)]
pub struct MemoryEventStore {
    tenants: Mutex<BTreeMap<TenantId, Rows>>,
    audit: std::sync::RwLock<Option<Arc<dyn AuditLog>>>,
    journal: Option<Arc<MemoryJournal>>,
    counters: watch::Counters,
    lost_tries: Mutex<Vec<LostTry>>,
    /// How many of the next calls of [`EventStore::set_subscriptions`] fail.
    #[cfg(test)]
    pub(crate) fail_sets: std::sync::atomic::AtomicU32,
    /// The next [`EventStore::keep_subscriptions`] with something to end leaves it, as when a sync
    /// that read the bindings before it writes them again.
    #[cfg(test)]
    pub(crate) late_sync: std::sync::atomic::AtomicBool,
}

impl MemoryEventStore {
    /// A store whose actions of people ([`super::resend`]) write their entries to `journal`.
    pub fn new(journal: Option<Arc<MemoryJournal>>) -> Self {
        Self {
            journal,
            ..Self::default()
        }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<TenantId, Rows>> {
        self.tenants.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// [`EventStore::publish`], and whom a stored event for a person names (`None` inside: erased).
    fn accept(&self, e: &NewEvent, limits: &EventLimits) -> (Published, Option<Option<UserId>>) {
        let mut all = self.lock();
        let cap = limits.bytes(all.values().map(Rows::stored).sum());
        let rows = all.entry(e.tenant).or_default();
        if rows.purged.contains(&e.app) {
            return (Published::NoApp, None);
        }
        let before = rows.stored();
        let now = crate::now();
        let never = (OffsetDateTime::UNIX_EPOCH, 0);
        let window = count(rows.window.unwrap_or(never), limits.tenant_rate, now);
        let old = rows.rates.get(&e.app).copied().unwrap_or(never);
        let (window, rate) = match (window, count(old, limits.app_rate, now)) {
            (Ok(w), Ok(r)) => (w, r),
            (a, b) => {
                let wait = a.err().unwrap_or_default().max(b.err().unwrap_or_default());
                return (Published::RateLimited(wait), None);
            }
        };
        let same = |o: &&Event| e.key_hash.is_some() && o.key_hash == e.key_hash;
        let mut old_key = None;
        if let Some(old) = rows
            .events
            .values()
            .filter(|o| o.row.app == e.app)
            .find(same)
        {
            if old.row.published_at + KEY_KEPT <= now {
                old_key = Some(old.row.id);
            } else if old.content_hash != e.content_hash {
                return (Published::KeyReused, None);
            } else {
                let answer = Published::Accepted {
                    event: old.row.id,
                    subscribers: old.subscribers,
                    repeated: true,
                };
                rows.window = Some(window);
                rows.rates.insert(e.app, rate);
                return (answer, None);
            }
        }
        let subs: Vec<Uuid> = rows
            .subs
            .iter()
            .filter(|(_, s)| {
                s.ended_at.is_none()
                    && matches(&s.wanted.topic, &e.topic)
                    && matches!(&s.wanted.source, EventSource::App { app, scopes, .. }
                        if *app == e.app && scopes.contains(&e.scope))
            })
            .map(|(id, _)| *id)
            .collect();
        if subs.len() > limits.fanout as usize {
            return (Published::TooManySubscribers, None);
        }
        let mut stored_for = None;
        if !subs.is_empty() {
            let cost = e.content.len() as i64 + ROW_BYTES * (1 + subs.len() as i64);
            let need = before + cost - cap;
            let (mut freed, mut touched, mut more) = (0, 0, false);
            // Choose first: a refused publish changes nothing.
            let mut gone = Vec::new();
            let settled = if need > 0 { rows.settled() } else { Vec::new() };
            for id in settled {
                let old = &rows.events[&id];
                if old.emptied {
                    continue;
                }
                if freed >= need {
                    break;
                }
                if touched >= BATCH as usize {
                    more = true;
                    break;
                }
                let deliveries = rows.deliveries.values().filter(|d| d.event == id).count();
                let keep = old.key_hash.is_some() && old.row.published_at + KEY_KEPT > now;
                let rows_gone = deliveries as i64 + i64::from(!keep);
                freed += old.row.content.len() as i64 + ROW_BYTES * rows_gone;
                touched += deliveries + 1;
                gone.push((id, keep));
            }
            let room = room(need, cost, freed, more);
            if room == Room::Full {
                return (Published::StorageFull, None);
            }
            rows.make_room(gone);
            if room == Room::MakeMore {
                return (Published::MakingRoom, None);
            }
            if let Some(old) = old_key.and_then(|id| rows.events.get_mut(&id)) {
                old.key_hash = None;
            }
            let person = e
                .on_behalf_of
                .filter(|p| rows.erased.get(p).is_none_or(|at| *at + ERASED_KEPT <= now));
            stored_for = e.on_behalf_of.map(|_| person);
            let row = StoredEvent {
                id: e.id,
                app: e.app,
                topic: e.topic.clone(),
                scope: e.scope.clone(),
                on_behalf_of: person,
                trace: e.trace.clone(),
                published_at: now,
                content: e.content.clone(),
            };
            let event = Event {
                row,
                emptied: false,
                key_hash: e.key_hash,
                content_hash: e.content_hash,
                subscribers: subs.len() as u32,
            };
            rows.events.insert(e.id, event);
            for id in &subs {
                let Some(s) = rows.subs.get_mut(id) else {
                    continue;
                };
                let full = s.waiting >= limits.waiting;
                let mut state = Try::new(e.id, now);
                if full {
                    state.finish(DeliveryState::Dead, Some("backlog_full"), now);
                } else {
                    s.waiting += 1;
                }
                let delivery = Delivery {
                    sub: *id,
                    event: e.id,
                    state,
                    replay: false,
                    claim: None,
                    started: false,
                    queued_at: now,
                };
                rows.deliveries.insert(Uuid::now_v7(), delivery);
            }
        }
        rows.window = Some(window);
        rows.rates.insert(e.app, rate);
        warn_when_filling(e.tenant, before, rows.stored(), cap);
        let answer = Published::Accepted {
            event: e.id,
            subscribers: subs.len() as u32,
            repeated: false,
        };
        (answer, stored_for)
    }
}

#[async_trait]
impl EventStore for MemoryEventStore {
    fn set_audit(&self, log: Arc<dyn AuditLog>) {
        *self.audit.write().unwrap_or_else(|e| e.into_inner()) = Some(log);
    }

    async fn set_subscriptions(
        &self,
        tenant: TenantId,
        app: NodeId,
        wanted: &[WantedSubscription],
    ) -> Result<u32> {
        #[cfg(test)]
        {
            use std::sync::atomic::Ordering::SeqCst;
            let left = |n: u32| n.checked_sub(1);
            if self.fail_sets.try_update(SeqCst, SeqCst, left).is_ok() {
                return Err(Error::Internal("the event store failed (test)".into()));
            }
        }
        let mut all = self.lock();
        let rows = all.entry(tenant).or_default();
        if rows.purged.contains(&app) {
            return Ok(0);
        }
        let now = crate::now();
        for s in rows.subs.values_mut().filter(|s| s.app == app) {
            if !wanted.iter().any(|w| w.key() == s.wanted.key()) {
                s.ended_at.get_or_insert(now);
            }
        }
        for w in wanted {
            if rows.purged.contains(&w.source.target()) {
                continue;
            }
            let found = rows
                .subs
                .values_mut()
                .find(|s| s.app == app && s.wanted.key() == w.key());
            match found {
                Some(s) => {
                    s.wanted = w.clone();
                    if s.ended_at.take().is_some() {
                        (s.active_since, s.health) = (now, Health::default());
                    }
                }
                None => {
                    let s = Sub {
                        app,
                        wanted: w.clone(),
                        ended_at: None,
                        active_since: now,
                        created_at: now,
                        waiting: 0,
                        health: Health::default(),
                        served_at: None,
                    };
                    rows.subs.insert(Uuid::now_v7(), s);
                }
            }
        }
        let active = |s: &&Sub| s.app == app && s.ended_at.is_none();
        Ok(rows.subs.values().filter(active).count() as u32)
    }

    async fn keep_subscriptions(
        &self,
        tenant: TenantId,
        app: NodeId,
        held: &[HeldBinding],
    ) -> Result<u32> {
        let mut all = self.lock();
        let Some(rows) = all.get_mut(&tenant) else {
            return Ok(0);
        };
        let now = crate::now();
        let mut changed = 0;
        #[cfg(test)]
        {
            let any = rows
                .subs
                .values()
                .any(|s| s.app == app && s.ended_at.is_none());
            if any
                && self
                    .late_sync
                    .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Ok(0);
            }
        }
        let active = |s: &&mut Sub| s.app == app && s.ended_at.is_none();
        for s in rows.subs.values_mut().filter(active) {
            match s.wanted.still_held(held) {
                None => s.ended_at = Some(now),
                Some(left) if left.len() < s.wanted.source.scopes().len() => {
                    if let EventSource::App { scopes, .. } = &mut s.wanted.source {
                        *scopes = left;
                    }
                }
                Some(_) => continue,
            }
            changed += 1;
        }
        Ok(changed)
    }

    async fn subscriptions(
        &self,
        tenant: TenantId,
        of: SubscriptionsOf,
    ) -> Result<Vec<(NodeId, WantedSubscription)>> {
        let all = self.lock();
        let subs = all.get(&tenant).into_iter().flat_map(|r| r.subs.values());
        Ok(subs
            .filter(|s| s.ended_at.is_none())
            .filter(|s| match (of, &s.wanted.source) {
                (SubscriptionsOf::Receiver(app), _) => s.app == app,
                (SubscriptionsOf::Publisher(p), EventSource::App { app, .. }) => *app == p,
                (SubscriptionsOf::Publisher(_), EventSource::Node(_)) => false,
            })
            .map(|s| (s.app, s.wanted.clone()))
            .collect())
    }

    async fn subscribed_apps(
        &self,
        tenant: TenantId,
        after: Option<NodeId>,
        limit: u32,
    ) -> Result<Vec<NodeId>> {
        let all = self.lock();
        let subs = all.get(&tenant).into_iter().flat_map(|r| r.subs.values());
        let apps: std::collections::BTreeSet<NodeId> = subs
            .filter(|s| s.ended_at.is_none() && after.is_none_or(|a| s.app > a))
            .map(|s| s.app)
            .collect();
        Ok(apps.into_iter().take(limit as usize).collect())
    }

    async fn publish(&self, e: &NewEvent, limits: &EventLimits) -> Result<Published> {
        let (answer, stored_for) = self.accept(e, limits);
        let log = self.audit.read().unwrap_or_else(|e| e.into_inner()).clone();
        if let (Published::Accepted { subscribers, .. }, Some(person), Some(log)) =
            (answer, stored_for, log)
        {
            let (ctx, entry) = audit_entry(e, person, subscribers);
            log.record(&ctx, entry).await?;
        }
        Ok(answer)
    }

    async fn claim(&self, round: &ClaimRound) -> Result<(Vec<Claimed>, Option<TenantId>)> {
        let mut all = self.lock();
        let now = crate::now();
        let mut due = Vec::new();
        for (tenant, rows) in all.iter_mut() {
            let ran_out: Vec<(Uuid, bool)> = rows
                .deliveries
                .iter()
                .filter(|(_, d)| d.claim.is_some_and(|(_, until)| until <= now))
                .map(|(id, d)| (*id, d.started))
                .collect();
            for (id, started) in ran_out {
                self.counters.lease_ran_out();
                if started {
                    let sub = rows.deliveries.get(&id).map(|d| d.sub);
                    if let Some(s) = sub.and_then(|s| rows.subs.get(&s)) {
                        let (tenant, app) = (*tenant, s.app);
                        let mut lost = self.lost_tries.lock().unwrap_or_else(|e| e.into_inner());
                        lost.push(LostTry { tenant, app });
                    }
                    rows.end(id, LEASE_RAN_OUT, now);
                } else if let Some(d) = rows.deliveries.get_mut(&id) {
                    d.claim = None;
                    (d.state.state, d.state.trial) = (DeliveryState::Waiting, false);
                }
            }
            if round.after.is_none_or(|a| *tenant > a) {
                let free = round.tenant_leases.saturating_sub(rows.leased());
                let mut subs: Vec<(OffsetDateTime, Uuid)> = rows
                    .subs
                    .keys()
                    .filter_map(|s| Some((rows.deliveries[&rows.due(*s, now)?].state.next_try, *s)))
                    .collect();
                subs.sort_unstable();
                due.extend(subs.iter().take(free as usize).map(|(_, s)| (*tenant, *s)));
            }
        }
        let (due, next) = in_turns(due, round.limit as usize, None);
        let mut out = Vec::new();
        for (tenant, sub) in due {
            let Some(rows) = all.get_mut(&tenant) else {
                continue;
            };
            let mut found = rows.due(sub, now);
            for _ in 0..LOST_PER_CLAIM {
                match found {
                    Some(id) if !rows.scope_held(id) => {
                        rows.end(id, Outcome::SubscriptionEnded, now);
                        found = rows.due(sub, now);
                    }
                    _ => break,
                }
            }
            let Some(id) = found.filter(|id| rows.scope_held(*id)) else {
                continue;
            };
            let (Some(s), Some(d)) = (rows.subs.get(&sub), rows.deliveries.get_mut(&id)) else {
                continue;
            };
            let claim = Uuid::now_v7();
            d.claim = Some((claim, now + round.lease));
            (d.state.state, d.state.trial) = (DeliveryState::Leased, s.health.pauses > 0);
            out.push(Claimed {
                lease: Lease {
                    tenant,
                    subscription: sub,
                    delivery: id,
                    claim,
                },
                app: s.app,
                binding: s.wanted.binding.clone(),
                topic: s.wanted.topic.clone(),
                target: s.wanted.source.target(),
                attempts: d.state.attempts,
                trial: d.state.trial,
                replay: d.replay,
            });
        }
        Ok((out, next))
    }

    async fn held(&self, lease: &Lease) -> Result<Option<Held>> {
        let all = self.lock();
        let now = crate::now();
        let Some(rows) = all.get(&lease.tenant) else {
            return Ok(None);
        };
        let held = || {
            let d = rows.deliveries.get(&lease.delivery)?;
            let (claim, until) = d.claim?;
            let s = rows.subs.get(&d.sub)?;
            let e = rows.events.get(&d.event);
            (claim == lease.claim && d.sub == lease.subscription).then(|| Held {
                app: s.app,
                subscription: s.wanted.clone(),
                active: s.ended_at.is_none(),
                attempts: d.state.attempts,
                replay: d.replay,
                started: d.started,
                expired: until <= now,
                event: e.map(|e| HeldEvent {
                    id: e.row.id,
                    app: e.row.app,
                    topic: e.row.topic.clone(),
                    scope: e.row.scope.clone(),
                    published_at: e.row.published_at,
                }),
            })
        };
        Ok(held())
    }

    async fn start(&self, lease: &Lease, extend: Duration) -> Result<Option<Item>> {
        let mut all = self.lock();
        let now = crate::now();
        let Some(rows) = all.get_mut(&lease.tenant) else {
            return Ok(None);
        };
        let active = rows
            .subs
            .get(&lease.subscription)
            .is_some_and(|s| s.ended_at.is_none())
            && rows.scope_held(lease.delivery);
        let Some(d) = rows.deliveries.get_mut(&lease.delivery) else {
            return Ok(None);
        };
        let current = d
            .claim
            .is_some_and(|(c, until)| c == lease.claim && until > now);
        if !active || !current || d.started || d.sub != lease.subscription {
            return Ok(None);
        }
        d.started = true;
        d.claim = Some((lease.claim, now + extend));
        Ok(rows
            .events
            .get(&d.event)
            .map(|e| Item::Event(e.row.clone())))
    }

    async fn done(&self, lease: &Lease, outcome: Outcome) -> Result<Option<Done>> {
        let mut all = self.lock();
        let now = crate::now();
        let Some(rows) = all.get_mut(&lease.tenant) else {
            return Ok(None);
        };
        let current = rows.deliveries.get(&lease.delivery).is_some_and(|d| {
            d.sub == lease.subscription && d.claim.is_some_and(|(c, _)| c == lease.claim)
        });
        if !current {
            return Ok(None);
        }
        let paused = rows.end(lease.delivery, outcome, now);
        Ok(Some(Done {
            state: rows.deliveries[&lease.delivery].state.state,
            more: rows.due(lease.subscription, now).is_some(),
            paused,
        }))
    }

    async fn clean(&self, tenant: TenantId, limit: u32) -> Result<u32> {
        let mut all = self.lock();
        let now = crate::now();
        let Some(rows) = all.get_mut(&tenant) else {
            return Ok(0);
        };
        let mut n = 0;
        for d in rows.deliveries.values_mut() {
            let old = d.state.state == DeliveryState::Waiting && d.queued_at + EVENT_KEPT <= now;
            if let Some(s) = rows.subs.get_mut(&d.sub).filter(|_| old && n < limit) {
                let ended = s.ended_at.is_some();
                let reason = if ended {
                    "subscription_ended"
                } else {
                    "expired"
                };
                d.state.finish(DeliveryState::Dead, Some(reason), now);
                s.waiting -= 1;
                n += 1;
            }
        }
        rows.deliveries.retain(|_, d| {
            let ended = d.state.finished_at.is_some_and(|at| at + DEAD_KEPT <= now);
            let gone = d.state.state == DeliveryState::Dropped
                || (d.state.state == DeliveryState::Dead && ended);
            let now_gone = gone && n < limit;
            n += u32::from(now_gone);
            !now_gone
        });
        for id in rows.settled() {
            let e = &rows.events[&id];
            let kept = if e.emptied { KEY_KEPT } else { EVENT_KEPT };
            if e.row.published_at + kept > now {
                continue;
            }
            let mut rest = 0;
            rows.deliveries.retain(|_, d| {
                let gone = d.event == id && n < limit;
                n += u32::from(gone);
                rest += u32::from(d.event == id && !gone);
                !gone
            });
            if rest == 0 && n < limit {
                n += 1;
                rows.events.remove(&id);
            }
        }
        let used: Vec<Uuid> = rows.deliveries.values().map(|d| d.sub).collect();
        rows.subs.retain(|id, s| {
            let old = s.ended_at.is_some_and(|at| at + EVENT_KEPT <= now);
            let gone = old && n < limit && !used.contains(id);
            n += u32::from(gone);
            !gone
        });
        Ok(n)
    }

    async fn stored_tenants(&self, after: Option<TenantId>, limit: u32) -> Result<Vec<TenantId>> {
        Ok(self
            .lock()
            .iter()
            .filter(|(t, _)| after.is_none_or(|a| **t > a))
            .filter(|(_, rows)| !rows.subs.is_empty() || !rows.events.is_empty())
            .map(|(t, _)| *t)
            .take(limit as usize)
            .collect())
    }

    async fn purge_app(&self, tenant: TenantId, app: NodeId, limit: u32) -> Result<u32> {
        let mut all = self.lock();
        let rows = all.entry(tenant).or_default();
        rows.purged.insert(app);
        let gone = |s: &Sub| s.app == app || s.wanted.source.target() == app;
        let subs: HashSet<Uuid> = rows
            .subs
            .iter()
            .filter(|(_, s)| gone(s))
            .map(|(id, _)| *id)
            .collect();
        let mut n = 0;
        let mut take = |yes: bool| {
            let yes = yes && n < limit;
            n += u32::from(yes);
            yes
        };
        rows.deliveries.retain(|_, d| {
            let yes = take(subs.contains(&d.sub));
            if let Some(s) = rows.subs.get_mut(&d.sub)
                && yes
                && d.state.finished_at.is_none()
            {
                s.waiting -= 1;
            }
            !yes
        });
        let used: HashSet<Uuid> = rows.deliveries.values().map(|d| d.sub).collect();
        rows.subs
            .retain(|id, s| !take(gone(s) && !used.contains(id)));
        if !rows.subs.values().any(gone) {
            rows.events.retain(|_, e| !take(e.row.app == app));
            rows.rates.retain(|a, _| !take(*a == app));
            rows.resends.remove(&app);
        }
        Ok(n)
    }

    async fn erase_person(&self, tenant: TenantId, user: UserId, limit: u32) -> Result<u32> {
        let mut all = self.lock();
        let rows = all.entry(tenant).or_default();
        rows.erased.insert(user, crate::now());
        let mut n = 0;
        for e in rows.events.values_mut() {
            if n < limit && e.row.on_behalf_of == Some(user) {
                e.row.on_behalf_of = None;
                n += 1;
            }
        }
        Ok(n)
    }

    /// Nothing is pending: in memory the caller erases a person at once.
    async fn erase_pending(&self, _budget: u32) -> Result<bool> {
        let now = crate::now();
        for rows in self.lock().values_mut() {
            rows.erased.retain(|_, at| *at + ERASED_KEPT > now);
        }
        Ok(false)
    }

    async fn list_subscriptions(
        &self,
        tenant: TenantId,
        app: NodeId,
        page: PageRequest,
    ) -> Result<Page<super::resend::SubscriptionRow>> {
        self.subscriptions_of(tenant, app, page)
    }

    async fn list_deliveries(
        &self,
        tenant: TenantId,
        app: NodeId,
        subscription: Uuid,
        state: Option<super::resend::ListedState>,
        page: PageRequest,
    ) -> Result<Option<Page<super::resend::DeliveryRow>>> {
        self.deliveries_of(tenant, app, subscription, state, page)
    }

    async fn act(
        &self,
        ctx: &Context,
        app: NodeId,
        subscription: Uuid,
        action: &super::resend::Action,
        starts: &[super::resend::BindingStart],
        limits: &EventLimits,
    ) -> Result<super::resend::Acted> {
        self.act_on(ctx, app, subscription, action, starts, limits)
    }

    fn counters(&self) -> &watch::Counters {
        &self.counters
    }

    fn take_lost_tries(&self) -> Vec<LostTry> {
        std::mem::take(&mut *self.lost_tries.lock().unwrap_or_else(|e| e.into_inner()))
    }

    async fn gauges(&self) -> Result<watch::Gauges> {
        let (all, now) = (self.lock(), crate::now());
        let mut g = watch::Gauges::default();
        for rows in all.values() {
            g.stored_bytes += rows.stored();
            let mut dead = HashSet::new();
            for d in rows.deliveries.values() {
                let ended = d
                    .state
                    .finished_at
                    .filter(|_| d.state.state == DeliveryState::Dead);
                if ended.is_some_and(|at| at > now - watch::DEAD_SPAN) {
                    dead.insert(d.sub);
                }
            }
            g.dead += dead.len() as u64;
            for (id, s) in rows.subs.iter().filter(|(_, s)| s.ended_at.is_none()) {
                g.paused += u64::from(s.health.pauses > 0);
                let mine = || rows.deliveries.values().filter(|d| d.sub == *id);
                if mine().any(|d| d.state.state == DeliveryState::Leased) {
                    continue;
                }
                let waits = mine().filter(|d| d.state.state == DeliveryState::Waiting);
                let Some(next) = waits.map(|d| d.state.next_try).min() else {
                    continue;
                };
                let since = [s.health.until, s.served_at, Some(s.active_since)];
                let since = since.into_iter().flatten().fold(next, OffsetDateTime::max);
                let due = Duration::try_from(now - since).unwrap_or_default();
                g.oldest_due = g.oldest_due.max(due);
            }
        }
        Ok(g)
    }

    async fn stored(&self, tenant: TenantId) -> Result<i64> {
        Ok(self.lock().get(&tenant).map_or(0, Rows::stored))
    }

    async fn stored_by_app(&self, tenant: TenantId) -> Result<Vec<(NodeId, i64)>> {
        let all = self.lock();
        let mut apps: BTreeMap<NodeId, i64> = BTreeMap::new();
        if let Some(rows) = all.get(&tenant) {
            for (id, e) in &rows.events {
                let n = rows.deliveries.values().filter(|d| d.event == *id).count();
                *apps.entry(e.row.app).or_default() +=
                    e.row.content.len() as i64 + ROW_BYTES * (1 + n as i64);
            }
        }
        Ok(apps.into_iter().collect())
    }
}

impl MemoryEventStore {
    /// Lets `by` go by for all rows (tests, also those of `ruum-runtime-api`).
    #[doc(hidden)]
    pub fn age(&self, by: Duration) {
        for rows in self.lock().values_mut() {
            for s in rows.subs.values_mut() {
                s.active_since -= by;
                s.created_at -= by;
                let times = [&mut s.ended_at, &mut s.health.until, &mut s.served_at];
                for at in times.into_iter().flatten() {
                    *at -= by;
                }
            }
            for e in rows.events.values_mut() {
                e.row.published_at -= by;
            }
            for d in rows.deliveries.values_mut() {
                d.queued_at -= by;
                d.state.next_try -= by;
                let times = [&mut d.state.last_try, &mut d.state.finished_at];
                for at in times.into_iter().flatten() {
                    *at -= by;
                }
                if let Some((_, until)) = &mut d.claim {
                    *until -= by;
                }
            }
            let rates = rows.rates.values_mut().chain(rows.resends.values_mut());
            for (at, _) in rows.window.iter_mut().chain(rates) {
                *at -= by;
            }
            for at in rows.erased.values_mut() {
                *at -= by;
            }
        }
    }
}

#[cfg(test)]
type LookedAt = (
    Vec<(DeliveryState, Option<String>)>,
    Vec<(bool, Option<UserId>, bool)>,
);

#[cfg(test)]
impl MemoryEventStore {
    /// Makes `app` the publisher of every stored event, and changes nothing else.
    pub(crate) fn set_publisher(&self, app: NodeId) {
        for rows in self.lock().values_mut() {
            for e in rows.events.values_mut() {
                e.row.app = app;
            }
        }
    }

    /// The deliveries, the events (whether emptied, for whom, whether with a key), the number of
    /// subscriptions and the bytes stored.
    pub(super) fn look<T>(&self, t: TenantId, f: impl Fn(LookedAt, usize, i64) -> T) -> T {
        let mut all = self.lock();
        let rows = all.entry(t).or_default();
        for (id, s) in &rows.subs {
            let open = |d: &&Delivery| d.sub == *id && d.state.finished_at.is_none();
            let n = rows.deliveries.values().filter(open).count();
            assert_eq!(s.waiting as usize, n, "a kept count is wrong");
        }
        let deliveries = rows.deliveries.values();
        let deliveries = deliveries.map(|d| (d.state.state, d.state.reason.clone()));
        let events = rows
            .events
            .values()
            .map(|e| (e.emptied, e.row.on_behalf_of, e.key_hash.is_some()));
        f(
            (deliveries.collect(), events.collect()),
            rows.subs.len(),
            rows.stored(),
        )
    }

    pub(super) fn leases(&self, tenant: TenantId) -> Vec<Lease> {
        let mut all = self.lock();
        let rows = all.entry(tenant).or_default();
        let lease = |(id, d): (&Uuid, &Delivery)| {
            Some(Lease {
                tenant,
                subscription: d.sub,
                delivery: *id,
                claim: d.claim?.0,
            })
        };
        rows.deliveries.iter().filter_map(lease).collect()
    }
}
