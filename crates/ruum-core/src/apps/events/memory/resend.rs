//! The lists and actions of [`crate::apps::events::resend`] in memory.

use super::super::resend::{
    Acted, Action, BindingStart, DeliveryRow, Letters, ListedState, MAX_LETTERS, MAX_REPLAY,
    RESEND_AGE, SubscriptionRow, entry_of, fits, page_of, parse_place, place_cursor,
    sendable_since,
};
use super::nodes::Times;
use super::*;
use crate::sharing::rules::{id_cursor, parse_id_cursor};

impl Rows {
    /// The dead letters of the subscription among `letters`, the oldest events first. `sendable`: only those
    /// whose event was published since then and has a scope of the subscription.
    fn letters(
        &self,
        sub: Uuid,
        letters: &Letters,
        sendable: Option<OffsetDateTime>,
        times: &Times,
    ) -> Vec<Uuid> {
        let Some(s) = self.subs.get(&sub) else {
            return Vec::new();
        };
        if matches!(s.wanted.source, EventSource::Node(_)) {
            return self.node_letters(sub, letters, sendable, times);
        }
        let fit = |event: &StoredEvent| {
            sendable.is_none_or(|since| {
                event.published_at >= since && s.wanted.source.scopes().contains(&event.scope)
            })
        };
        let mut found: Vec<(OffsetDateTime, Uuid)> = self
            .deliveries
            .iter()
            .filter(|(id, d)| {
                d.sub == sub
                    && d.state.state == DeliveryState::Dead
                    && letters.ids().is_none_or(|ids| ids.contains(id))
            })
            .filter_map(|(id, d)| Some((&self.events.get(&d.event)?.row, id)))
            .filter(|(e, _)| fit(e))
            .map(|(e, id)| (e.published_at, *id))
            .collect();
        found.sort_unstable();
        found.into_iter().map(|(_, id)| id).collect()
    }

    /// The events that a replay sends, the oldest first.
    fn replayable(&self, sub: Uuid, from: OffsetDateTime, to: OffsetDateTime) -> Vec<Uuid> {
        let Some(s) = self.subs.get(&sub) else {
            return Vec::new();
        };
        let has = |event: Uuid, of: fn(DeliveryState) -> bool| {
            self.deliveries
                .values()
                .any(|d| d.event == event && d.sub == sub && of(d.state.state))
        };
        let mut found: Vec<&Event> = self
            .events
            .values()
            .filter(|e| !e.emptied && (from..=to).contains(&e.row.published_at))
            .filter(|e| s.wanted.source.scopes().contains(&e.row.scope))
            .filter(|e| has(e.row.id, |s| s == DeliveryState::Delivered))
            .filter(|e| !has(e.row.id, DeliveryState::holds_event))
            .collect();
        found.sort_unstable_by_key(|e| (e.row.published_at, e.row.id));
        found.into_iter().map(|e| e.row.id).collect()
    }

    fn discard(&mut self, sub: Uuid, letters: &Letters, times: &Times) -> Acted {
        let ids = self.letters(sub, letters, None, times);
        let n = ids.len().min(MAX_LETTERS);
        for id in &ids[..n] {
            self.deliveries.remove(id);
        }
        Acted::Done {
            count: n as u32,
            more: n < ids.len(),
        }
    }

    fn redeliver(
        &mut self,
        sub: Uuid,
        (letters, times): (&Letters, &Times),
        since: OffsetDateTime,
        limits: &EventLimits,
        now: OffsetDateTime,
    ) -> Acted {
        let ids = self.letters(sub, letters, Some(since.max(now - RESEND_AGE)), times);
        let found = ids.len().min(MAX_LETTERS + 1);
        let waiting = self.subs.get(&sub).map_or(0, |s| s.waiting);
        if found == 0 {
            return Acted::Done {
                count: 0,
                more: false,
            };
        }
        let free = limits.waiting.saturating_sub(waiting) as usize;
        let Some(n) = fits(letters, found, free) else {
            return Acted::BacklogFull;
        };
        let never = (OffsetDateTime::UNIX_EPOCH, 0);
        match count_many(
            self.window.unwrap_or(never),
            limits.tenant_rate,
            now,
            n as u32,
        ) {
            Ok(w) => self.window = Some(w),
            Err(wait) => return Acted::RateLimited(wait),
        }
        for id in &ids[..n] {
            if let Some(d) = self.deliveries.get_mut(id) {
                d.queued_at = now;
                let last_try = d.state.last_try;
                d.state = Try {
                    last_try,
                    ..Try::new(d.event, now)
                };
            }
        }
        if let Some(s) = self.subs.get_mut(&sub) {
            s.waiting += n as u32;
        }
        Acted::Done {
            count: n as u32,
            more: n < found,
        }
    }

    fn replay(
        &mut self,
        sub: Uuid,
        (events, places): (Vec<Uuid>, Vec<i64>),
        limits: &EventLimits,
        cap: i64,
        now: OffsetDateTime,
    ) -> Acted {
        let n = (events.len() + places.len()) as u32;
        let waiting = self.subs.get(&sub).map_or(0, |s| s.waiting);
        if n > limits.waiting.saturating_sub(waiting) {
            return Acted::BacklogFull;
        }
        let never = (OffsetDateTime::UNIX_EPOCH, 0);
        let window = self.window.unwrap_or(never);
        let window = match count_many(window, limits.tenant_rate, now, n) {
            Ok(w) => w,
            Err(wait) => return Acted::RateLimited(wait),
        };
        let cost = ROW_BYTES * i64::from(n);
        let need = self.stored() + cost - cap;
        let (mut freed, mut gone) = (0, Vec::new());
        for id in self.settled() {
            if freed >= need {
                break;
            }
            let old = &self.events[&id];
            if old.emptied || events.contains(&id) {
                continue;
            }
            let deliveries = self.deliveries.values().filter(|d| d.event == id).count();
            let keep = old.key_hash.is_some() && old.row.published_at + KEY_KEPT > now;
            let rows_gone = deliveries as i64 + i64::from(!keep);
            freed += old.row.content.len() as i64 + ROW_BYTES * rows_gone;
            gone.push((id, keep));
        }
        if room(need, cost, freed, false) == Room::Full {
            return Acted::StorageFull;
        }
        self.make_room(gone);
        self.window = Some(window);
        for event in events {
            let delivery = Delivery {
                sub,
                event,
                seq: None,
                state: Try::new(event, now),
                replay: true,
                claim: None,
                started: false,
                queued_at: now,
            };
            self.deliveries.insert(Uuid::now_v7(), delivery);
        }
        for seq in places {
            let d = Delivery::of_place(sub, seq, true, now);
            self.deliveries.insert(Uuid::now_v7(), d);
        }
        if let Some(s) = self.subs.get_mut(&sub) {
            s.waiting += n;
        }
        Acted::Done {
            count: n,
            more: false,
        }
    }
}

impl MemoryEventStore {
    pub(super) fn subscriptions_of(
        &self,
        tenant: TenantId,
        app: NodeId,
        page: PageRequest,
    ) -> Result<Page<SubscriptionRow>> {
        let after = page.cursor.as_ref().map(parse_place).transpose()?;
        let all = self.lock();
        let Some(rows) = all.get(&tenant) else {
            return Ok(Page::empty());
        };
        let place = |id: &Uuid, s: &Sub| (s.ended_at.is_some(), *id);
        let mut subs: Vec<(&Uuid, &Sub)> = rows
            .subs
            .iter()
            .filter(|(id, s)| s.app == app && after.is_none_or(|a| place(id, s) > a))
            .collect();
        subs.sort_unstable_by_key(|(id, s)| place(id, s));
        let row = |(id, s): (&Uuid, &Sub)| {
            // None of Ruum's own events (the docs of `apps::events::resend`).
            let shown = |d: &&Delivery| d.sub == *id && d.seq.is_none();
            let mine = || rows.deliveries.values().filter(shown);
            let mut dead = std::collections::BTreeMap::new();
            for d in mine().filter(|d| d.state.state == DeliveryState::Dead) {
                let reason = d.state.reason.clone().unwrap_or_else(|| "unknown".into());
                *dead.entry(reason).or_default() += 1;
            }
            SubscriptionRow {
                id: *id,
                wanted: s.wanted.clone(),
                paused: s.health.pauses > 0,
                paused_until: s.health.until,
                active_since: s.active_since,
                ended_at: s.ended_at,
                created_at: s.created_at,
                waiting: match s.wanted.source {
                    EventSource::App { .. } => s.waiting,
                    EventSource::Node(_) => 0,
                },
                oldest_waiting: mine()
                    .filter(|d| d.state.finished_at.is_none())
                    .map(|d| d.queued_at)
                    .min(),
                dead,
            }
        };
        let limit = page.limit();
        let subs = subs.into_iter().take(limit as usize + 1).map(row).collect();
        Ok(page_of(subs, limit, |s: &SubscriptionRow| {
            place_cursor(s.ended_at.is_some(), s.id)
        }))
    }

    pub(super) fn deliveries_of(
        &self,
        tenant: TenantId,
        app: NodeId,
        subscription: Uuid,
        state: Option<ListedState>,
        page: PageRequest,
    ) -> Result<Option<Page<DeliveryRow>>> {
        let after = page.cursor.as_ref().map(parse_id_cursor).transpose()?;
        let all = self.lock();
        let Some(rows) = all.get(&tenant) else {
            return Ok(None);
        };
        let Some(s) = rows.subs.get(&subscription).filter(|s| s.app == app) else {
            return Ok(None);
        };
        let limit = page.limit();
        let found = rows
            .deliveries
            .iter()
            .rev()
            .filter(|(id, d)| d.sub == subscription && after.is_none_or(|a| **id < a))
            .filter(|(_, d)| {
                let listed = ListedState::of(d.state.state);
                listed.is_some() && (state.is_none() || listed == state)
            })
            .filter_map(|(id, d)| {
                let e = &rows.events.get(&d.event)?.row;
                let waits = d.state.state == DeliveryState::Waiting && s.ended_at.is_none();
                Some(DeliveryRow {
                    id: *id,
                    event: e.id,
                    topic: e.topic.clone(),
                    state: d.state.state,
                    reason: d.state.reason.clone(),
                    attempts: d.state.attempts,
                    last_status: d.state.status,
                    replay: d.replay,
                    published_at: e.published_at,
                    last_try: d.state.last_try,
                    next_try: waits.then(|| {
                        s.health
                            .until
                            .map_or(d.state.next_try, |u| u.max(d.state.next_try))
                    }),
                    finished_at: d.state.finished_at,
                })
            })
            .take(limit as usize + 1)
            .collect();
        Ok(Some(page_of(found, limit, |d: &DeliveryRow| {
            id_cursor(d.id)
        })))
    }

    pub(super) fn act_on(
        &self,
        ctx: &Context,
        app: NodeId,
        subscription: Uuid,
        action: &Action,
        starts: &[BindingStart],
        limits: &EventLimits,
    ) -> Result<Acted> {
        let times = self.times(ctx.tenant);
        let mut all = self.lock();
        let cap = limits.bytes(all.values().map(Rows::stored).sum());
        let now = crate::now();
        let Some(rows) = all.get_mut(&ctx.tenant) else {
            return Ok(Acted::NoSubscription);
        };
        let Some(s) = rows.subs.get(&subscription).filter(|s| s.app == app) else {
            return Ok(Acted::NoSubscription);
        };
        if s.ended_at.is_some() && !matches!(action, Action::Discard(_)) {
            return Ok(Acted::Ended);
        }
        let since = sendable_since(s.active_since, &s.wanted, starts);
        let acted = match action {
            Action::Discard(letters) => rows.discard(subscription, letters, &times),
            Action::Redeliver(letters) => {
                rows.redeliver(subscription, (letters, &times), since, limits, now)
            }
            Action::Replay { from, to, dry_run } => {
                let from = (*from).max(since).max(now - EVENT_KEPT);
                let events = rows.replayable(subscription, from, *to);
                let places = rows.places_to_replay(subscription, (from, *to), &times);
                let n = events.len() + places.len();
                if n > MAX_REPLAY {
                    return Ok(Acted::TooMany);
                }
                if *dry_run || n == 0 {
                    return Ok(Acted::Done {
                        count: n as u32,
                        more: false,
                    });
                }
                rows.replay(subscription, (events, places), limits, cap, now)
            }
        };
        if let (Acted::Done { count: n @ 1.., .. }, Some(journal)) = (acted, &self.journal) {
            journal.append(ctx, entry_of(app, subscription, action, n)?)?;
        }
        Ok(acted)
    }
}
