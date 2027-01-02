//! The lists and actions of [`crate::apps::events::resend`] in memory.

use super::super::resend::{
    Acted, Action, BindingStart, DeliveryRow, Letters, ListedState, MAX_LETTERS, MAX_REPLAY,
    RESEND_AGE, SubscriptionRow, entry_of, fits, page_of, parse_place, place_cursor,
    sendable_since,
};
use super::*;
use crate::sharing::rules::{id_cursor, parse_id_cursor};

impl Rows {
    /// The window of what the people of `app` send again.
    fn resent(&self, app: NodeId) -> Window {
        let never = (OffsetDateTime::UNIX_EPOCH, 0);
        self.resends.get(&app).copied().unwrap_or(never)
    }

    /// The dead letters of the subscription among `letters`, the oldest events first. `sendable`: only those
    /// whose event was published since then and has a scope of the subscription.
    fn letters(&self, sub: Uuid, letters: &Letters, sendable: Option<OffsetDateTime>) -> Vec<Uuid> {
        let Some(s) = self.subs.get(&sub) else {
            return Vec::new();
        };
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

    fn discard(&mut self, sub: Uuid, letters: &Letters) -> Acted {
        let ids = self.letters(sub, letters, None);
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
        letters: &Letters,
        since: OffsetDateTime,
        limits: &EventLimits,
        now: OffsetDateTime,
    ) -> Acted {
        let ids = self.letters(sub, letters, Some(since.max(now - RESEND_AGE)));
        let found = ids.len().min(MAX_LETTERS + 1);
        let Some((app, waiting)) = self.subs.get(&sub).map(|s| (s.app, s.waiting)) else {
            return Acted::NoSubscription;
        };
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
        match count_many(self.resent(app), resend_cap(limits), now, n as u32) {
            Ok(w) => self.resends.insert(app, w),
            Err(wait) => return Acted::RateLimited(wait),
        };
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
        events: Vec<Uuid>,
        limits: &EventLimits,
        cap: i64,
        now: OffsetDateTime,
    ) -> Acted {
        let n = events.len() as u32;
        let Some((app, waiting)) = self.subs.get(&sub).map(|s| (s.app, s.waiting)) else {
            return Acted::NoSubscription;
        };
        if n > limits.waiting.saturating_sub(waiting) {
            return Acted::BacklogFull;
        }
        let window = match count_many(self.resent(app), resend_cap(limits), now, n) {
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
        self.resends.insert(app, window);
        for event in events {
            let delivery = Delivery {
                sub,
                event,
                state: Try::new(event, now),
                replay: true,
                claim: None,
                started: false,
                queued_at: now,
            };
            self.deliveries.insert(Uuid::now_v7(), delivery);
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
            // This store has no events of Ruum itself: a delivery always has an event.
            let mine = || rows.deliveries.values().filter(|d| d.sub == *id);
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
                waiting: s.waiting,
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
        let mut all = self.lock();
        let cap = limits.bytes(all.values().map(Rows::stored).sum());
        let now = crate::now();
        let Some(rows) = all.get_mut(&ctx.tenant) else {
            return Ok(Acted::NoSubscription);
        };
        let Some(s) = rows.subs.get(&subscription).filter(|s| s.app == app) else {
            return Ok(Acted::NoSubscription);
        };
        let ended = s.ended_at.is_some();
        let since = sendable_since(s.active_since, &s.wanted, starts);
        if !matches!(action, Action::Discard(_)) {
            match count_many(rows.resent(app), limits.resend_rate, now, RESEND_LOOK) {
                Ok(w) => rows.resends.insert(app, w),
                Err(wait) => return Ok(Acted::RateLimited(wait)),
            };
            if ended {
                return Ok(Acted::Ended);
            }
        }
        let acted = match action {
            Action::Discard(letters) => rows.discard(subscription, letters),
            Action::Redeliver(letters) => rows.redeliver(subscription, letters, since, limits, now),
            Action::Replay { from, to, dry_run } => {
                let from = (*from).max(since).max(now - EVENT_KEPT);
                let events = rows.replayable(subscription, from, *to);
                if events.len() > MAX_REPLAY {
                    return Ok(Acted::TooMany);
                }
                if *dry_run || events.is_empty() {
                    return Ok(Acted::Done {
                        count: events.len() as u32,
                        more: false,
                    });
                }
                rows.replay(subscription, events, limits, cap, now)
            }
        };
        if let (Acted::Done { count: n @ 1.., .. }, Some(journal)) = (acted, &self.journal) {
            journal.append(ctx, entry_of(app, subscription, action, n)?)?;
        }
        Ok(acted)
    }
}
