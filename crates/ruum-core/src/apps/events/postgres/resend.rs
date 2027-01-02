//! The lists and actions of [`crate::apps::events::resend`] on Postgres. An action takes its locks in the
//! order of the docs of `apps::events`: the usage row, the subscription, its deliveries, their events.

use super::super::resend::{
    Acted, Action, BindingStart, DeliveryRow, Letters, ListedState, MAX_LETTERS, MAX_REPLAY,
    RESEND_AGE, SubscriptionRow, entry_of, fits, page_of, parse_place, place_cursor,
    sendable_since,
};
use super::nodes;
use super::*;
use crate::sharing::rules::{id_cursor, parse_id_cursor};

/// The looks for room of one replay: each removes about [`BATCH`] rows, and the largest replay needs room
/// for 10,000.
const REPLAY_ROOM_TRIES: u32 = 24;

/// The locked subscription of an action.
struct Target {
    /// The subscription is one of Ruum's own events.
    node: bool,
    active: bool,
    /// Events from before it are not sent again ([`sendable_since`]).
    since: OffsetDateTime,
    scopes: Vec<String>,
    waiting: u32,
    now: OffsetDateTime,
}

/// The tenant's usage row under the lock of an action.
struct Usage {
    stored: i64,
    window: (OffsetDateTime, u32),
}

fn sum(row: &PgRow) -> Result<u32> {
    Ok(u32::try_from(row.try_get::<i64, _>("n")?).unwrap_or(u32::MAX))
}

impl PgEventStore {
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
        let dry_run = matches!(action, Action::Replay { dry_run: true, .. });
        let cap = match action {
            Action::Replay { dry_run: false, .. } => limits.bytes(self.total().await?),
            _ => 0,
        };
        let mut tx = self.tenant(tenant).await?;
        // A count waits for nobody and holds up no publish.
        let usage = if dry_run {
            None
        } else {
            let (stored, window, _) = lock_usage(&mut tx, tenant).await?;
            Some(Usage { stored, window })
        };
        let row = sqlx::query(if dry_run {
            "select state = 'active' as active, active_since, app_node_id, binding, topic, \
                    target_node_id, api, scopes, waiting, clock_timestamp() as now \
             from app_event_subscriptions where tenant_id = $1 and id = $2 and app_node_id = $3"
        } else {
            "select state = 'active' as active, active_since, app_node_id, binding, topic, \
                    target_node_id, api, scopes, waiting, clock_timestamp() as now \
             from app_event_subscriptions where tenant_id = $1 and id = $2 and app_node_id = $3 \
             for no key update"
        })
        .bind(tenant)
        .bind(subscription)
        .bind(app)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(Acted::NoSubscription);
        };
        let wanted = subscription_of(&row)?.1;
        let sub = Target {
            node: matches!(wanted.source, EventSource::Node(_)),
            active: row.try_get("active")?,
            since: sendable_since(row.try_get("active_since")?, &wanted, starts),
            scopes: row.try_get("scopes")?,
            waiting: unsigned(&row, "waiting")?,
            now: row.try_get("now")?,
        };
        if !sub.active && !matches!(action, Action::Discard(_)) {
            return Ok(Acted::Ended);
        }
        let acted = match action {
            Action::Discard(letters) => {
                discard(&mut tx, tenant, subscription, letters, sub.node).await?
            }
            Action::Redeliver(letters) => {
                redeliver(&mut tx, tenant, subscription, letters, &sub, usage, limits).await?
            }
            Action::Replay { from, to, .. } => {
                let range = (*from, *to);
                replay(
                    &mut tx,
                    tenant,
                    subscription,
                    range,
                    &sub,
                    usage,
                    limits,
                    cap,
                )
                .await?
            }
        };
        if let Acted::Done {
            count: count @ 1.., ..
        } = acted
            && !dry_run
        {
            let entry = entry_of(app, subscription, action, count)?;
            crate::journal::postgres::append(&mut tx, ctx, entry).await?;
            tx.commit().await?;
        }
        Ok(acted)
    }
}

/// The chosen dead letters, the oldest events first, at most one more than [`MAX_LETTERS`]. `sendable`: only
/// those that can be sent again (the docs of `apps::events::resend`).
async fn letters_of(
    tx: &mut Tx,
    tenant: TenantId,
    subscription: Uuid,
    letters: &Letters,
    sendable: Option<&Target>,
    node: bool,
) -> Result<Vec<Uuid>> {
    let since = sendable.map(|s| s.since.max(s.now - RESEND_AGE));
    if node {
        return nodes::letters(tx, tenant, subscription, letters, since).await;
    }
    let ids = sqlx::query_scalar(
        "select d.id from app_event_deliveries d \
         join app_events e on e.tenant_id = $1 and e.id = d.event_id \
         where d.tenant_id = $1 and d.subscription_id = $2 and d.state = 'dead' \
           and ($3::uuid[] is null or d.id = any($3)) \
           and ($4::timestamptz is null or (e.published_at >= $4 and e.scope = any($5))) \
         order by e.published_at, d.id limit $6 for update of d",
    )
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

async fn discard(
    tx: &mut Tx,
    tenant: TenantId,
    subscription: Uuid,
    letters: &Letters,
    node: bool,
) -> Result<Acted> {
    let mut ids = letters_of(tx, tenant, subscription, letters, None, node).await?;
    let more = ids.len() > MAX_LETTERS;
    ids.truncate(MAX_LETTERS);
    let events: Vec<Option<Uuid>> = sqlx::query_scalar(
        "delete from app_event_deliveries where tenant_id = $1 and id = any($2) returning event_id",
    )
    .bind(tenant)
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?;
    let count = events.len() as u32;
    close_events(tx, tenant, events.into_iter().flatten().collect()).await?;
    free_bytes(tx, tenant, ROW_BYTES * i64::from(count)).await?;
    Ok(Acted::Done { count, more })
}

/// Stores the window of the publish rate, and what was added to the storage.
async fn charge(
    tx: &mut Tx,
    tenant: TenantId,
    added: i64,
    window: (OffsetDateTime, u32),
) -> Result<()> {
    sqlx::query(
        "update app_event_usage set stored_bytes = stored_bytes + $2, window_at = $3, \
                window_count = $4 where tenant_id = $1",
    )
    .bind(tenant)
    .bind(added)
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
    letters: &Letters,
    sub: &Target,
    usage: Option<Usage>,
    limits: &EventLimits,
) -> Result<Acted> {
    let mut ids = letters_of(tx, tenant, subscription, letters, Some(sub), sub.node).await?;
    let found = ids.len();
    let (Some(usage), 1..) = (usage, found) else {
        return Ok(Acted::Done {
            count: 0,
            more: false,
        });
    };
    let free = limits.waiting.saturating_sub(sub.waiting) as usize;
    let n = match fits(letters, found, free) {
        Some(n) => n,
        None => return Ok(Acted::BacklogFull),
    };
    ids.truncate(n);
    let window = match count_many(usage.window, limits.tenant_rate, sub.now, n as u32) {
        Ok(w) => w,
        Err(wait) => return Ok(Acted::RateLimited(wait)),
    };
    sqlx::query(
        "update app_event_deliveries set state = 'waiting', attempts = 0, reason = null, \
                last_status = null, finished_at = null, next_try = $3, queued_at = $3 \
         where tenant_id = $1 and id = any($2)",
    )
    .bind(tenant)
    .bind(&ids)
    .bind(sub.now)
    .execute(&mut **tx)
    .await?;
    add_waiting(tx, tenant, subscription, n as u32).await?;
    charge(tx, tenant, 0, window).await?;
    Ok(Acted::Done {
        count: n as u32,
        more: n < found,
    })
}

#[allow(clippy::too_many_arguments)]
async fn replay(
    tx: &mut Tx,
    tenant: TenantId,
    subscription: Uuid,
    (from, to): (OffsetDateTime, OffsetDateTime),
    sub: &Target,
    usage: Option<Usage>,
    limits: &EventLimits,
    cap: i64,
) -> Result<Acted> {
    let since = from.max(sub.since).max(sub.now - EVENT_KEPT);
    // The subscription is no condition of the inner search: with old statistics Postgres would then read all
    // deliveries of the subscription for each event, not the few of the event.
    let events: Vec<Uuid> = sqlx::query_scalar(
        "select e.id from app_events e cross join lateral \
             (select array_agg(d.state) filter (where d.subscription_id = $2) as states \
              from app_event_deliveries d where d.tenant_id = $1 and d.event_id = e.id) x \
         where e.tenant_id = $1 and e.content is not null \
           and e.published_at >= $3 and e.published_at <= $4 and e.scope = any($5) \
           and 'delivered' = any(x.states) \
           and not x.states && array['waiting', 'leased', 'dead'] \
         order by e.published_at, e.id limit $6",
    )
    .bind(tenant)
    .bind(subscription)
    .bind(since)
    .bind(to)
    .bind(&sub.scopes)
    .bind(MAX_REPLAY as i64 + 1)
    .fetch_all(&mut **tx)
    .await?;
    let places = match sub.node {
        true => nodes::replayable(tx, tenant, subscription, (since, to)).await?,
        false => Vec::new(),
    };
    let n = (events.len() + places.len()) as u32;
    if n as usize > MAX_REPLAY {
        return Ok(Acted::TooMany);
    }
    let done = Acted::Done {
        count: n,
        more: false,
    };
    let (Some(usage), 1..) = (usage, n) else {
        return Ok(done);
    };
    if n > limits.waiting.saturating_sub(sub.waiting) {
        return Ok(Acted::BacklogFull);
    }
    let window = match count_many(usage.window, limits.tenant_rate, sub.now, n) {
        Ok(w) => w,
        Err(wait) => return Ok(Acted::RateLimited(wait)),
    };
    let ids: Vec<Uuid> = events.iter().map(|_| Uuid::now_v7()).collect();
    sqlx::query(
        "insert into app_event_deliveries (tenant_id, id, subscription_id, event_id, replay, next_try, \
                queued_at) \
         select $1, x.id, $2, x.event, true, $5, $5 from unnest($3::uuid[], $4::uuid[]) as x (id, event)",
    )
    .bind(tenant)
    .bind(subscription)
    .bind(&ids)
    .bind(&events)
    .bind(sub.now)
    .execute(&mut **tx)
    .await?;
    nodes::insert(tx, tenant, subscription, &places, true, sub.now).await?;
    add_waiting(tx, tenant, subscription, n).await?;
    // Before the look for room, which takes only events that nobody waits for.
    sqlx::query("update app_events set open = open + 1 where tenant_id = $1 and id = any($2)")
        .bind(tenant)
        .bind(&events)
        .execute(&mut **tx)
        .await?;
    let cost = ROW_BYTES * i64::from(n);
    let need = usage.stored + cost - cap;
    let mut freed = 0;
    for _ in 0..REPLAY_ROOM_TRIES {
        if freed >= need {
            break;
        }
        let chosen = PgEventStore::choose_room(tx, tenant, need - freed, sub.now).await?;
        if chosen.freed == 0 {
            break;
        }
        PgEventStore::remove(tx, tenant, &chosen).await?;
        freed += chosen.freed;
    }
    // The rule of a publish. Nothing of this transaction stays when it does not fit.
    if room(need, cost, freed, false) == Room::Full {
        return Ok(Acted::StorageFull);
    }
    charge(tx, tenant, cost - freed, window).await?;
    warn_when_filling(tenant, usage.stored, usage.stored + cost - freed, cap);
    Ok(done)
}
