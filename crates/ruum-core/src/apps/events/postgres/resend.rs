//! The lists and actions of [`crate::apps::events::resend`] on Postgres. An action first searches without a
//! lock, so a call that sends and deletes nothing holds up no publish of the space. Only one that has
//! something to do takes its locks, in the order of the docs of `apps::events`: the usage row, the row of
//! the app's windows, the subscription, its deliveries, their events. Then it looks again, because what it
//! found can have changed.

use super::super::resend::{
    Acted, Action, BindingStart, DeliveryRow, Letters, ListedState, MAX_LETTERS, MAX_REPLAY,
    RESEND_AGE, SubscriptionRow, entry_of, fits, page_of, parse_place, place_cursor,
    sendable_since,
};
use super::*;
use crate::sharing::rules::{id_cursor, parse_id_cursor};

/// The looks for room of one replay: each removes about [`BATCH`] rows, and the largest replay needs room
/// for 10,000.
const REPLAY_ROOM_TRIES: u32 = 24;

/// The subscription of an action.
struct Target {
    active: bool,
    /// Events from before it are not sent again ([`sendable_since`]).
    since: OffsetDateTime,
    scopes: Vec<String>,
    waiting: u32,
    now: OffsetDateTime,
}

/// What an action takes: dead letters, or the events of a replay.
struct Picked {
    ids: Vec<Uuid>,
    /// `all` left others.
    more: bool,
}

/// The subscription `$2` of the app `$3`.
macro_rules! target {
    () => {
        "select state = 'active' as active, active_since, app_node_id, binding, topic, \
                target_node_id, api, scopes, waiting, clock_timestamp() as now \
         from app_event_subscriptions where tenant_id = $1 and id = $2 and app_node_id = $3"
    };
}

/// See [`letters_of`].
macro_rules! letters {
    () => {
        "select d.id from app_event_deliveries d \
         join app_events e on e.tenant_id = $1 and e.id = d.event_id \
         where d.tenant_id = $1 and d.subscription_id = $2 and d.state = 'dead' \
           and ($3::uuid[] is null or d.id = any($3)) \
           and ($4::timestamptz is null or (e.published_at >= $4 and e.scope = any($5))) \
         order by e.published_at, d.id limit $6"
    };
}

/// See [`replayable`]. The subscription is no condition of the inner search: with old statistics Postgres
/// would then read all deliveries of the subscription for each event, not the few of the event.
macro_rules! replayable {
    ($only:literal) => {
        concat!(
            "select e.id from app_events e cross join lateral \
                 (select array_agg(d.state) filter (where d.subscription_id = $2) as states \
                  from app_event_deliveries d where d.tenant_id = $1 and d.event_id = e.id) x \
             where e.tenant_id = $1 and e.content is not null \
               and e.published_at >= $3 and e.published_at <= $4 and e.scope = any($5) \
               and 'delivered' = any(x.states) \
               and not x.states && array['waiting', 'leased', 'dead'] ",
            $only,
            " order by e.published_at, e.id limit $6"
        )
    };
}

fn sum(row: &PgRow) -> Result<u32> {
    Ok(u32::try_from(row.try_get::<i64, _>("n")?).unwrap_or(u32::MAX))
}

impl PgEventStore {
    /// Counts [`RESEND_LOOK`] for a call in the window of the app, in a transaction of its own: so a dry run
    /// and a call that sends nothing count too, and none holds up a publish of the app while it reads.
    async fn look(
        &self,
        tenant: TenantId,
        app: NodeId,
        subscription: Uuid,
        limits: &EventLimits,
    ) -> Result<std::result::Result<(), Acted>> {
        let mut tx = self.tenant(tenant).await?;
        let row: Option<(OffsetDateTime, i32, OffsetDateTime)> = sqlx::query_as(
            "insert into app_event_rates as r (tenant_id, app_node_id) \
             select s.tenant_id, s.app_node_id from app_event_subscriptions s \
             where s.id = $3 and s.tenant_id = $1 and s.app_node_id = $2 \
             on conflict (tenant_id, app_node_id) do update set resend_count = r.resend_count \
             returning resend_at, resend_count, clock_timestamp()",
        )
        .bind(tenant)
        .bind(app)
        .bind(subscription)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((at, n, now)) = row else {
            return Ok(Err(Acted::NoSubscription));
        };
        match count_many((at, n as u32), limits.resend_rate, now, RESEND_LOOK) {
            Ok(window) => store_window(&mut tx, tenant, app, window).await?,
            Err(wait) => return Ok(Err(Acted::RateLimited(wait))),
        }
        tx.commit().await?;
        Ok(Ok(()))
    }

    pub(super) async fn subscriptions_of(
        &self,
        tenant: TenantId,
        app: NodeId,
        page: PageRequest,
    ) -> Result<Page<SubscriptionRow>> {
        let after = page.cursor.as_ref().map(parse_place).transpose()?;
        let mut tx = self.tenant(tenant).await?;
        let rows = sqlx::query(
            "select id, app_node_id, binding, topic, target_node_id, api, scopes, pauses > 0 as paused, \
                    paused_until, active_since, ended_at, created_at, \
                    case when source = 'app' then waiting else 0 end as waiting, \
                    (select min(d.queued_at) from app_event_deliveries d where d.tenant_id = $1 \
                        and d.subscription_id = s.id and d.state in ('waiting', 'leased') \
                        and d.event_id is not null) as oldest \
             from app_event_subscriptions s where s.tenant_id = $1 and s.app_node_id = $2 \
               and ($3::bool is null or (s.state = 'ended', s.id) > ($3, $4)) \
             order by s.state = 'ended', s.id limit $5",
        )
        .bind(tenant)
        .bind(app)
        .bind(after.map(|a| a.0))
        .bind(after.map(|a| a.1))
        .bind(i64::from(page.limit()) + 1)
        .fetch_all(&mut *tx)
        .await?;
        let mut subs = Vec::with_capacity(rows.len());
        for row in &rows {
            subs.push(SubscriptionRow {
                id: row.try_get("id")?,
                wanted: subscription_of(row)?.1,
                paused: row.try_get("paused")?,
                paused_until: row.try_get("paused_until")?,
                active_since: row.try_get("active_since")?,
                ended_at: row.try_get("ended_at")?,
                created_at: row.try_get("created_at")?,
                waiting: unsigned(row, "waiting")?,
                oldest_waiting: row.try_get("oldest")?,
                dead: Default::default(),
            });
        }
        let mut page = page_of(subs, page.limit(), |s: &SubscriptionRow| {
            place_cursor(s.ended_at.is_some(), s.id)
        });
        let ids: Vec<Uuid> = page.items.iter().map(|s| s.id).collect();
        let dead = sqlx::query(
            "select subscription_id, coalesce(reason, 'unknown') as reason, count(*) as n \
             from app_event_deliveries where tenant_id = $1 and subscription_id = any($2) \
               and state = 'dead' and event_id is not null group by 1, 2",
        )
        .bind(tenant)
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        for row in &dead {
            let id: Uuid = row.try_get("subscription_id")?;
            if let Some(s) = page.items.iter_mut().find(|s| s.id == id) {
                s.dead.insert(row.try_get("reason")?, sum(row)?);
            }
        }
        Ok(page)
    }

    pub(super) async fn deliveries_of(
        &self,
        tenant: TenantId,
        app: NodeId,
        subscription: Uuid,
        state: Option<ListedState>,
        page: PageRequest,
    ) -> Result<Option<Page<DeliveryRow>>> {
        let after = page.cursor.as_ref().map(parse_id_cursor).transpose()?;
        let states = [
            DeliveryState::Waiting,
            DeliveryState::Leased,
            DeliveryState::Delivered,
            DeliveryState::Dead,
        ];
        let states = states
            .into_iter()
            .filter(|s| state.is_none() || ListedState::of(*s) == state);
        let states: Vec<&str> = states.map(DeliveryState::as_str).collect();
        let mut tx = self.tenant(tenant).await?;
        let found: Option<i32> = sqlx::query_scalar(
            "select 1 from app_event_subscriptions \
             where tenant_id = $1 and id = $2 and app_node_id = $3",
        )
        .bind(tenant)
        .bind(subscription)
        .bind(app)
        .fetch_optional(&mut *tx)
        .await?;
        if found.is_none() {
            return Ok(None);
        }
        let rows = sqlx::query(
            "select d.id, d.event_id, e.topic, d.state, d.reason, d.attempts, d.last_status, d.replay, \
                    e.published_at, d.last_try, d.finished_at, \
                    case when d.state = 'waiting' and s.state = 'active' \
                        then greatest(d.next_try, s.paused_until) end as next_try \
             from app_event_deliveries d \
             join app_events e on e.tenant_id = $1 and e.id = d.event_id \
             join app_event_subscriptions s on s.tenant_id = $1 and s.id = d.subscription_id \
             where d.tenant_id = $1 and d.subscription_id = $2 and d.state = any($3) \
               and ($4::uuid is null or d.id < $4) order by d.id desc limit $5",
        )
        .bind(tenant)
        .bind(subscription)
        .bind(states)
        .bind(after)
        .bind(i64::from(page.limit()) + 1)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut found = Vec::with_capacity(rows.len());
        for row in &rows {
            let status: Option<i32> = row.try_get("last_status")?;
            found.push(DeliveryRow {
                id: row.try_get("id")?,
                event: row.try_get("event_id")?,
                topic: row.try_get("topic")?,
                state: DeliveryState::parse(row.try_get("state")?)?,
                reason: row.try_get("reason")?,
                attempts: unsigned(row, "attempts")?,
                last_status: status.and_then(|s| u16::try_from(s).ok()),
                replay: row.try_get("replay")?,
                published_at: row.try_get("published_at")?,
                last_try: row.try_get("last_try")?,
                next_try: row.try_get("next_try")?,
                finished_at: row.try_get("finished_at")?,
            });
        }
        Ok(Some(page_of(found, page.limit(), |d: &DeliveryRow| {
            id_cursor(d.id)
        })))
    }

    pub(super) async fn act_on(
        &self,
        ctx: &Context,
        app: NodeId,
        subscription: Uuid,
        action: &Action,
        starts: &[BindingStart],
        limits: &EventLimits,
    ) -> Result<Acted> {
        let tenant = ctx.tenant;
        if !matches!(action, Action::Discard(_))
            && let Err(refused) = self.look(tenant, app, subscription, limits).await?
        {
            return Ok(refused);
        }
        let dry_run = matches!(action, Action::Replay { dry_run: true, .. });
        let cap = match action {
            Action::Replay { dry_run: false, .. } => limits.bytes(self.total().await?),
            _ => 0,
        };
        let mut tx = self.tenant(tenant).await?;
        // Without a lock: it waits for nobody and holds up no publish.
        let Some(sub) = target(&mut tx, tenant, app, subscription, starts, false).await? else {
            return Ok(Acted::NoSubscription);
        };
        let window = window_of(&mut tx, tenant, app, false).await?;
        let first = pick(
            &mut tx,
            tenant,
            subscription,
            action,
            &sub,
            window,
            limits,
            None,
        );
        let first = match first.await? {
            Ok(picked) => picked,
            Err(answer) => return Ok(answer),
        };
        if dry_run {
            return Ok(Acted::Done {
                count: first.ids.len() as u32,
                more: false,
            });
        }

        let (stored, _, _) = lock_usage(&mut tx, tenant).await?;
        let window = window_of(&mut tx, tenant, app, true).await?;
        let Some(sub) = target(&mut tx, tenant, app, subscription, starts, true).await? else {
            return Ok(Acted::NoSubscription);
        };
        let again = pick(
            &mut tx,
            tenant,
            subscription,
            action,
            &sub,
            window,
            limits,
            Some(&first.ids),
        );
        let Picked { ids, more } = match again.await? {
            Ok(picked) => picked,
            Err(answer) => return Ok(answer),
        };
        let count = ids.len() as u32;
        if !matches!(action, Action::Discard(_)) {
            match count_many(window, resend_cap(limits), sub.now, count) {
                Ok(window) => store_window(&mut tx, tenant, app, window).await?,
                Err(wait) => return Ok(Acted::RateLimited(wait)),
            }
        }
        match action {
            Action::Discard(_) => discard(&mut tx, tenant, &ids).await?,
            Action::Redeliver(_) => {
                redeliver(&mut tx, tenant, subscription, &ids, sub.now).await?;
            }
            Action::Replay { .. } => {
                if !replay(&mut tx, tenant, subscription, &ids, sub.now, stored, cap).await? {
                    return Ok(Acted::StorageFull);
                }
            }
        }
        let entry = entry_of(app, subscription, action, count)?;
        crate::journal::postgres::append(&mut tx, ctx, entry).await?;
        tx.commit().await?;
        Ok(Acted::Done { count, more })
    }
}

/// The subscription, when it is the app's. `lock`: for the rest of the transaction.
async fn target(
    tx: &mut Tx,
    tenant: TenantId,
    app: NodeId,
    subscription: Uuid,
    starts: &[BindingStart],
    lock: bool,
) -> Result<Option<Target>> {
    let sql = if lock {
        concat!(target!(), " for no key update")
    } else {
        target!()
    };
    let row = sqlx::query(sql)
        .bind(tenant)
        .bind(subscription)
        .bind(app)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(Target {
        active: row.try_get("active")?,
        since: sendable_since(
            row.try_get("active_since")?,
            &subscription_of(&row)?.1,
            starts,
        ),
        scopes: row.try_get("scopes")?,
        waiting: unsigned(&row, "waiting")?,
        now: row.try_get("now")?,
    }))
}

/// The window of what the people of the app send again.
async fn window_of(
    tx: &mut Tx,
    tenant: TenantId,
    app: NodeId,
    lock: bool,
) -> Result<(OffsetDateTime, u32)> {
    let sql = if lock {
        "select resend_at, resend_count from app_event_rates \
         where tenant_id = $1 and app_node_id = $2 for no key update"
    } else {
        "select resend_at, resend_count from app_event_rates \
         where tenant_id = $1 and app_node_id = $2"
    };
    let window: Option<(OffsetDateTime, i32)> = sqlx::query_as(sql)
        .bind(tenant)
        .bind(app)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(window.map_or((OffsetDateTime::UNIX_EPOCH, 0), |(at, n)| (at, n as u32)))
}

/// What the action takes, or its answer when it changes nothing. `found`: what the search without a lock
/// found. With it the rows are locked, and a replay looks only at those events, so its work under the locks
/// is bounded by what it sends, not by what the space stores.
#[allow(clippy::too_many_arguments)]
async fn pick(
    tx: &mut Tx,
    tenant: TenantId,
    subscription: Uuid,
    action: &Action,
    sub: &Target,
    window: (OffsetDateTime, u32),
    limits: &EventLimits,
    found: Option<&[Uuid]>,
) -> Result<std::result::Result<Picked, Acted>> {
    if !matches!(action, Action::Discard(_)) {
        if !sub.active {
            return Ok(Err(Acted::Ended));
        }
        // Before the search: of many calls at the same time only the first searches under the locks.
        if let Err(wait) = count_many(window, resend_cap(limits), sub.now, 0) {
            return Ok(Err(Acted::RateLimited(wait)));
        }
    }
    let lock = found.is_some();
    let mut ids = match action {
        Action::Discard(letters) => {
            letters_of(tx, tenant, subscription, letters, None, lock).await?
        }
        Action::Redeliver(letters) => {
            letters_of(tx, tenant, subscription, letters, Some(sub), lock).await?
        }
        Action::Replay { from, to, .. } => {
            replayable(tx, tenant, subscription, (*from, *to), sub, found).await?
        }
    };
    let n = ids.len();
    if n == 0 {
        return Ok(Err(Acted::Done {
            count: 0,
            more: false,
        }));
    }
    let free = limits.waiting.saturating_sub(sub.waiting) as usize;
    let fit = match action {
        Action::Discard(_) => Some(n.min(MAX_LETTERS)),
        Action::Redeliver(letters) => fits(letters, n, free),
        Action::Replay { .. } if n > MAX_REPLAY => return Ok(Err(Acted::TooMany)),
        Action::Replay { dry_run, .. } => (*dry_run || n <= free).then_some(n),
    };
    let Some(fit) = fit else {
        return Ok(Err(Acted::BacklogFull));
    };
    ids.truncate(fit);
    Ok(Ok(Picked { ids, more: fit < n }))
}

/// The chosen dead letters, the oldest events first, at most one more than [`MAX_LETTERS`]. `sendable`: only
/// those that can be sent again (the docs of `apps::events::resend`).
async fn letters_of(
    tx: &mut Tx,
    tenant: TenantId,
    subscription: Uuid,
    letters: &Letters,
    sendable: Option<&Target>,
    lock: bool,
) -> Result<Vec<Uuid>> {
    let since = sendable.map(|s| s.since.max(s.now - RESEND_AGE));
    let sql = if lock {
        concat!(letters!(), " for update of d")
    } else {
        letters!()
    };
    let ids = sqlx::query_scalar(sql)
        .bind(tenant)
        .bind(subscription)
        .bind(letters.ids())
        .bind(since)
        .bind(sendable.map_or(&[][..], |s| &s.scopes))
        .bind(MAX_LETTERS as i64 + 1)
        .fetch_all(&mut **tx)
        .await?;
    Ok(ids)
}

/// The events that a replay sends, the oldest first, at most one more than [`MAX_REPLAY`]. `found`: only
/// those of them.
async fn replayable(
    tx: &mut Tx,
    tenant: TenantId,
    subscription: Uuid,
    (from, to): (OffsetDateTime, OffsetDateTime),
    sub: &Target,
    found: Option<&[Uuid]>,
) -> Result<Vec<Uuid>> {
    let since = from.max(sub.since).max(sub.now - EVENT_KEPT);
    let query = match found {
        None => sqlx::query_scalar(replayable!("")),
        Some(_) => sqlx::query_scalar(replayable!("and e.id = any($7)")),
    };
    let query = query
        .bind(tenant)
        .bind(subscription)
        .bind(since)
        .bind(to)
        .bind(&sub.scopes)
        .bind(MAX_REPLAY as i64 + 1);
    let query = match found {
        None => query,
        Some(ids) => query.bind(ids),
    };
    Ok(query.fetch_all(&mut **tx).await?)
}

async fn discard(tx: &mut Tx, tenant: TenantId, letters: &[Uuid]) -> Result<()> {
    let events: Vec<Uuid> = sqlx::query_scalar(
        "delete from app_event_deliveries where tenant_id = $1 and id = any($2) returning event_id",
    )
    .bind(tenant)
    .bind(letters)
    .fetch_all(&mut **tx)
    .await?;
    let bytes = ROW_BYTES * events.len() as i64;
    close_events(tx, tenant, events).await?;
    free_bytes(tx, tenant, bytes).await
}

/// Stores the window of what the people of the app send again. The windows of new events are not touched.
async fn store_window(
    tx: &mut Tx,
    tenant: TenantId,
    app: NodeId,
    window: (OffsetDateTime, u32),
) -> Result<()> {
    sqlx::query(
        "update app_event_rates set resend_at = $3, resend_count = $4 \
         where tenant_id = $1 and app_node_id = $2",
    )
    .bind(tenant)
    .bind(app)
    .bind(window.0)
    .bind(i32::try_from(window.1).unwrap_or(i32::MAX))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn add_waiting(tx: &mut Tx, tenant: TenantId, subscription: Uuid, n: u32) -> Result<()> {
    sqlx::query(
        "update app_event_subscriptions set waiting = waiting + $3 where tenant_id = $1 and id = $2",
    )
    .bind(tenant)
    .bind(subscription)
    .bind(n as i32)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn redeliver(
    tx: &mut Tx,
    tenant: TenantId,
    subscription: Uuid,
    letters: &[Uuid],
    now: OffsetDateTime,
) -> Result<()> {
    sqlx::query(
        "update app_event_deliveries set state = 'waiting', attempts = 0, reason = null, \
                last_status = null, finished_at = null, next_try = $3, queued_at = $3 \
         where tenant_id = $1 and id = any($2)",
    )
    .bind(tenant)
    .bind(letters)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    add_waiting(tx, tenant, subscription, letters.len() as u32).await
}

/// Whether the storage of the tenant had room. If not, the caller ends the transaction.
async fn replay(
    tx: &mut Tx,
    tenant: TenantId,
    subscription: Uuid,
    events: &[Uuid],
    now: OffsetDateTime,
    stored: i64,
    cap: i64,
) -> Result<bool> {
    let n = events.len() as u32;
    let ids: Vec<Uuid> = events.iter().map(|_| Uuid::now_v7()).collect();
    sqlx::query(
        "insert into app_event_deliveries (tenant_id, id, subscription_id, event_id, replay, next_try, \
                queued_at) \
         select $1, x.id, $2, x.event, true, $5, $5 from unnest($3::uuid[], $4::uuid[]) as x (id, event)",
    )
    .bind(tenant)
    .bind(subscription)
    .bind(&ids)
    .bind(events)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    add_waiting(tx, tenant, subscription, n).await?;
    // Before the look for room, which takes only events that nobody waits for.
    sqlx::query("update app_events set open = open + 1 where tenant_id = $1 and id = any($2)")
        .bind(tenant)
        .bind(events)
        .execute(&mut **tx)
        .await?;
    let cost = ROW_BYTES * i64::from(n);
    let need = stored + cost - cap;
    let mut freed = 0;
    for _ in 0..REPLAY_ROOM_TRIES {
        if freed >= need {
            break;
        }
        let chosen = PgEventStore::choose_room(tx, tenant, need - freed, now).await?;
        if chosen.freed == 0 {
            break;
        }
        PgEventStore::remove(tx, tenant, &chosen).await?;
        freed += chosen.freed;
    }
    // The rule of a publish. Nothing of this transaction stays when it does not fit.
    if room(need, cost, freed, false) == Room::Full {
        return Ok(false);
    }
    free_bytes(tx, tenant, freed - cost).await?;
    warn_when_filling(tenant, stored, stored + cost - freed, cap);
    Ok(true)
}
