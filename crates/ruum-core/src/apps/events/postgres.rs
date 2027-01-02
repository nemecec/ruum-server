//! The Postgres [`EventStore`] (migration 0102). The order of locks is in the docs of
//! [`super`]. Each statement names its tenant; the reads over all tenants (which queue is due, which
//! leases ran out, whom to erase) run as the system and give only IDs.

mod look;
mod resend;

use super::*;
use crate::db_pool::begin_tenant_with_timeout;
use sqlx::Row;
use sqlx::postgres::PgRow;
use std::sync::Mutex;
use std::time::Instant;

/// The longest statement.
const STATEMENT_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest wait for a lock: less than Postgres waits (1 s) before it looks for a deadlock.
const LOCK_TIMEOUT: Duration = Duration::from_millis(900);
/// The tenants that one round of claims visits.
const TENANTS_PER_ROUND: i32 = 500;
/// The leases that ran out which one round ends.
const EXPIRED_PER_ROUND: i64 = 100;
/// How long a round goes on to claim. The runtime API waits 10 s for its answer; what it does not hear
/// of waits until the lease ends.
const CLAIM_TIME: Duration = Duration::from_secs(3);
/// The settled events that a publish reads at a time when it looks for room.
const ROOM_STEP: i64 = 50;
/// How long the sum of all tenants' storage is used again.
const TOTAL_KEPT: Duration = Duration::from_secs(10);

type Tx = sqlx::Transaction<'static, sqlx::Postgres>;

/// The Postgres [`EventStore`].
#[derive(Debug)]
pub struct PgEventStore {
    pool: sqlx::PgPool,
    /// What all tenants store, and when it was read.
    total: Mutex<Option<(Instant, i64)>>,
    total_kept: Duration,
    statement_timeout: Duration,
    lock_timeout: Duration,
    counters: watch::Counters,
    /// See [`EventStore::take_lost_tries`].
    lost_tries: Mutex<Vec<LostTry>>,
}

/// The settled events that a publish removes for room.
#[derive(Default)]
struct Chosen {
    /// They lose only their content and deliveries: their idempotency keys are still needed.
    keep: Vec<Uuid>,
    go: Vec<Uuid>,
    freed: i64,
    /// The search stopped at its limit, and other settled events are left.
    more: bool,
}

/// What [`PgEventStore::claim_next`] did.
enum Next {
    Claimed(Claimed),
    /// It ended a delivery of a scope that the binding lost.
    Lost,
    /// Nothing is due, or the subscription is locked or taken.
    Nothing,
}

/// A locked subscription.
struct Locked {
    now: OffsetDateTime,
    health: Health,
}

fn secs(d: Duration) -> f64 {
    d.as_secs_f64()
}

fn millis(d: Duration) -> String {
    format!("{}ms", d.as_millis())
}

fn unsigned(row: &PgRow, column: &str) -> Result<u32> {
    Ok(u32::try_from(row.try_get::<i32, _>(column)?).unwrap_or(0))
}

/// Locks the tenant's usage row, and makes it when it is missing. The bytes stored, the publish
/// window and the time after the lock.
async fn lock_usage(
    tx: &mut Tx,
    tenant: TenantId,
) -> Result<(i64, (OffsetDateTime, u32), OffsetDateTime)> {
    let row = sqlx::query(
        "insert into app_event_usage as u (tenant_id) values ($1) \
         on conflict (tenant_id) do update set stored_bytes = u.stored_bytes \
         returning stored_bytes, window_at, window_count, clock_timestamp() as now",
    )
    .bind(tenant)
    .fetch_one(&mut **tx)
    .await?;
    let window = (row.try_get("window_at")?, unsigned(&row, "window_count")?);
    Ok((row.try_get("stored_bytes")?, window, row.try_get("now")?))
}

async fn free_bytes(tx: &mut Tx, tenant: TenantId, bytes: i64) -> Result<()> {
    if bytes != 0 {
        sqlx::query(
            "update app_event_usage set stored_bytes = stored_bytes - $2 where tenant_id = $1",
        )
        .bind(tenant)
        .bind(bytes)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Locks an existing subscription, whatever its state.
async fn lock_subscription(tx: &mut Tx, tenant: TenantId, id: Uuid) -> Result<Option<Locked>> {
    let row = sqlx::query(
        "select failed_events, pauses, looks, paused_until, clock_timestamp() as now \
         from app_event_subscriptions where tenant_id = $1 and id = $2 for no key update",
    )
    .bind(tenant)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(Locked {
        now: row.try_get("now")?,
        health: Health {
            failed: row.try_get("failed_events")?,
            pauses: unsigned(&row, "pauses")?,
            looks: unsigned(&row, "looks")?,
            until: row.try_get("paused_until")?,
        },
    }))
}

/// Ends the try of a leased delivery whose subscription is locked. `expired`: only when its lease
/// ran out. `None`: `claim` does not hold it.
async fn end_try(
    tx: &mut Tx,
    lease: &Lease,
    sub: &mut Locked,
    outcome: Outcome,
    expired: bool,
) -> Result<Option<(DeliveryState, bool)>> {
    let row = sqlx::query(
        "select coalesce(event_id, id) as event, event_id, attempts, trial, next_try, last_try, \
                started_at is not null as started \
         from app_event_deliveries \
         where tenant_id = $1 and id = $2 and subscription_id = $3 and claim_id = $4 \
           and state = 'leased' and (not $5 or lease_until <= clock_timestamp()) for update",
    )
    .bind(lease.tenant)
    .bind(lease.delivery)
    .bind(lease.subscription)
    .bind(lease.claim)
    .bind(expired)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let mut d = Try {
        event: row.try_get("event")?,
        state: DeliveryState::Leased,
        attempts: unsigned(&row, "attempts")?,
        trial: row.try_get("trial")?,
        next_try: row.try_get("next_try")?,
        last_try: row.try_get("last_try")?,
        status: None,
        reason: None,
        finished_at: None,
    };
    let mut paused = false;
    if expired && !row.try_get::<bool, _>("started")? {
        // Nobody called the app: back into the queue as it was.
        (d.state, d.trial) = (DeliveryState::Waiting, false);
    } else {
        paused = settle(&mut sub.health, &mut d, outcome, sub.now, rand::random());
    }
    sqlx::query(
        "update app_event_deliveries set state = $3, attempts = $4, trial = false, next_try = $5, \
                last_try = $6, last_status = coalesce($7, last_status), \
                reason = case when $3 = 'delivered' then null else coalesce($8, reason) end, \
                finished_at = $9, claim_id = null, lease_until = null, started_at = null \
         where tenant_id = $1 and id = $2",
    )
    .bind(lease.tenant)
    .bind(lease.delivery)
    .bind(d.state.as_str())
    .bind(d.attempts as i32)
    .bind(d.next_try)
    .bind(d.last_try)
    .bind(d.status.map(i32::from))
    .bind(&d.reason)
    .bind(d.finished_at)
    .execute(&mut **tx)
    .await?;
    let h = &sub.health;
    sqlx::query(
        "update app_event_subscriptions set failed_events = $3, pauses = $4, looks = $5, \
                paused_until = $6, waiting = waiting - $7, served_at = clock_timestamp() \
         where tenant_id = $1 and id = $2",
    )
    .bind(lease.tenant)
    .bind(lease.subscription)
    .bind(&h.failed)
    .bind(h.pauses as i32)
    .bind(h.looks as i32)
    .bind(h.until)
    .bind(i32::from(d.state != DeliveryState::Waiting))
    .execute(&mut **tx)
    .await?;
    if !d.state.holds_event() {
        close_event(tx, lease.tenant, row.try_get("event_id")?).await?;
    }
    Ok(Some((d.state, paused)))
}

/// One delivery less needs the event.
async fn close_event(tx: &mut Tx, tenant: TenantId, event: Option<Uuid>) -> Result<()> {
    if let Some(event) = event {
        sqlx::query("update app_events set open = open - 1 where tenant_id = $1 and id = $2")
            .bind(tenant)
            .bind(event)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// Counts deliveries that were just deleted off their events: `events` has one entry for each
/// delivery that held its event.
async fn close_events(tx: &mut Tx, tenant: TenantId, events: Vec<Uuid>) -> Result<()> {
    if !events.is_empty() {
        sqlx::query(
            "update app_events e set open = e.open - c.n \
             from (select id, count(*)::int as n from unnest($2::uuid[]) as x (id) group by id) c \
             where e.tenant_id = $1 and e.id = c.id",
        )
        .bind(tenant)
        .bind(events)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

fn subscription_of(row: &PgRow) -> Result<(NodeId, WantedSubscription)> {
    let target: NodeId = row.try_get("target_node_id")?;
    let source = match row.try_get("api")? {
        Some(api) => EventSource::App {
            app: target,
            api,
            scopes: row.try_get("scopes")?,
        },
        None => EventSource::Node(target),
    };
    let wanted = WantedSubscription {
        binding: row.try_get("binding")?,
        topic: row.try_get("topic")?,
        source,
    };
    Ok((row.try_get("app_node_id")?, wanted))
}

fn event_of(row: &PgRow) -> Result<StoredEvent> {
    Ok(StoredEvent {
        id: row.try_get("id")?,
        app: row.try_get("source_app_id")?,
        topic: row.try_get("topic")?,
        scope: row.try_get("scope")?,
        on_behalf_of: row.try_get("on_behalf_of")?,
        trace: row.try_get("trace")?,
        published_at: row.try_get("published_at")?,
        content: row.try_get("content")?,
    })
}

/// What a claim of the subscription `s` may take now: `d`.
macro_rules! due_delivery {
    () => {
        "select d.id, d.next_try from app_event_deliveries d \
         where d.tenant_id = s.tenant_id and d.subscription_id = s.id and d.state = 'waiting' \
           and d.next_try <= statement_timestamp() order by d.next_try, d.id limit 1"
    };
}

/// [`EventStore::claim`]: `$1` after this tenant, `$2` the tenants to visit, `$3` the leases of a
/// tenant. `t` steps from tenant to tenant by the index of the queue. One row for each due
/// subscription, and one without for a visited tenant that has none.
const DUE_SQL: &str = concat!(
    "with recursive t (tenant_id, n) as ( \
         (select tenant_id, 1 from app_event_deliveries \
          where state = 'waiting' and ($1::uuid is null or tenant_id > $1) \
          order by tenant_id limit 1) \
         union all \
         select (select j.tenant_id from app_event_deliveries j \
                 where j.state = 'waiting' and j.tenant_id > t.tenant_id \
                 order by j.tenant_id limit 1), t.n + 1 \
         from t where t.tenant_id is not null and t.n < $2) \
     select t.tenant_id, q.id from t \
     cross join lateral (select count(*) as n from app_event_deliveries l \
         where l.tenant_id = t.tenant_id and l.state = 'leased') u \
     left join lateral ( \
         select s.id, w.next_try from app_event_subscriptions s cross join lateral ( \
             select d.next_try from (",
    due_delivery!(),
    ") d where s.pauses = 0 \
             union all \
             select s.paused_until where s.pauses > 0 limit 1) w \
         where s.tenant_id = t.tenant_id and s.state = 'active' and s.waiting > 0 \
           and (s.paused_until is null or s.paused_until <= statement_timestamp()) \
           and not exists (select 1 from app_event_deliveries l where l.tenant_id = s.tenant_id \
                and l.subscription_id = s.id and l.state = 'leased') \
         order by w.next_try limit greatest($3 - u.n, 0)) q on true \
     where t.tenant_id is not null order by t.tenant_id, q.next_try"
);

impl PgEventStore {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self {
            pool,
            total: Mutex::default(),
            total_kept: TOTAL_KEPT,
            statement_timeout: STATEMENT_TIMEOUT,
            lock_timeout: LOCK_TIMEOUT,
            counters: watch::Counters::default(),
            lost_tries: Mutex::default(),
        }
    }

    /// The same store that reads the sum of all tenants' storage each time.
    #[cfg(test)]
    pub(super) fn with_fresh_total(mut self) -> Self {
        self.total_kept = Duration::ZERO;
        self
    }

    /// The same store with other bounds, for a test that holds a lock.
    #[cfg(test)]
    pub(super) fn with_timeouts(mut self, timeout: Duration) -> Self {
        self.statement_timeout = timeout;
        self.lock_timeout = timeout;
        self
    }

    /// A transaction of one tenant, with a bound on each statement and lock.
    async fn tenant(&self, tenant: TenantId) -> Result<Tx> {
        begin_tenant_with_timeout(
            &self.pool,
            tenant,
            self.statement_timeout,
            self.lock_timeout,
        )
        .await
    }

    /// A transaction over all tenants, with the same bounds.
    async fn system(&self) -> Result<Tx> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "select set_config('ruum.system', 'on', true), \
                    set_config('statement_timeout', $1, true), \
                    set_config('lock_timeout', $2, true)",
        )
        .bind(millis(self.statement_timeout))
        .bind(millis(self.lock_timeout))
        .execute(&mut *tx)
        .await?;
        Ok(tx)
    }

    /// What all tenants store, at most [`TOTAL_KEPT`] old. So the cap of the platform is not exact;
    /// the one of the tenant is.
    async fn total(&self) -> Result<i64> {
        let kept = *self.total.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, total)) = kept
            && at.elapsed() < self.total_kept
        {
            return Ok(total);
        }
        let mut tx = self.system().await?;
        let total: i64 = sqlx::query_scalar(
            "select coalesce(sum(stored_bytes), 0)::bigint from app_event_usage",
        )
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        *self.total.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), total));
        Ok(total)
    }

    /// Ends leases that ran out, until [`CLAIM_TIME`] after `began`; the next round goes on.
    async fn release_expired(&self, began: Instant) -> Result<()> {
        let mut tx = self.system().await?;
        let rows = sqlx::query(
            "select d.tenant_id, d.subscription_id, d.id, d.claim_id, s.app_node_id, \
                    d.started_at is not null as started \
             from app_event_deliveries d \
             join app_event_subscriptions s on s.tenant_id = d.tenant_id and s.id = d.subscription_id \
             where d.state = 'leased' and d.lease_until <= statement_timestamp() \
             order by d.lease_until limit $1",
        )
        .bind(EXPIRED_PER_ROUND)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        for row in rows {
            if began.elapsed() >= CLAIM_TIME {
                self.counters.claim_failed();
                break;
            }
            let lease = Lease {
                tenant: row.try_get("tenant_id")?,
                subscription: row.try_get("subscription_id")?,
                delivery: row.try_get("id")?,
                claim: row.try_get("claim_id")?,
            };
            match self.release(&lease).await {
                Ok(false) => {}
                Ok(true) => {
                    self.counters.lease_ran_out();
                    // A lease that ran out cannot start any more, so what the search saw still holds.
                    if row.try_get("started")? {
                        let (tenant, app) = (lease.tenant, row.try_get("app_node_id")?);
                        let mut lost = self.lost_tries.lock().unwrap_or_else(|e| e.into_inner());
                        lost.push(LostTry { tenant, app });
                    }
                }
                Err(e) => {
                    self.counters.claim_failed();
                    let error = crate::providers::store::error_text(&e);
                    tracing::warn!(tenant = %lease.tenant, error = %error, "a lease of an app event that ran out stays for now");
                }
            }
        }
        Ok(())
    }

    /// Whether the lease was there and ended.
    async fn release(&self, lease: &Lease) -> Result<bool> {
        let mut tx = self.tenant(lease.tenant).await?;
        if let Some(mut sub) = lock_subscription(&mut tx, lease.tenant, lease.subscription).await?
            && end_try(&mut tx, lease, &mut sub, LEASE_RAN_OUT, true)
                .await?
                .is_some()
        {
            tx.commit().await?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Leases the delivery that is due for the subscription, when it still is. Before it, ends those of
    /// a scope that the binding lost, each in a transaction of its own: so no transaction of a claim
    /// locks two events (the module docs of `apps::events`).
    async fn claim_one(
        &self,
        tenant: TenantId,
        subscription: Uuid,
        round: &ClaimRound,
    ) -> Result<Option<Claimed>> {
        for _ in 0..LOST_PER_CLAIM {
            match self.claim_next(tenant, subscription, round).await? {
                Next::Claimed(c) => return Ok(Some(c)),
                Next::Nothing => return Ok(None),
                Next::Lost => {}
            }
        }
        Ok(None)
    }

    async fn claim_next(
        &self,
        tenant: TenantId,
        subscription: Uuid,
        round: &ClaimRound,
    ) -> Result<Next> {
        let mut tx = self.tenant(tenant).await?;
        // The claims of one tenant take turns, so the count of its leases is exact.
        sqlx::query("select pg_advisory_xact_lock(hashtextextended('app-events:' || $1::text, 0))")
            .bind(tenant)
            .execute(&mut *tx)
            .await?;
        let sub = sqlx::query(
            "select s.app_node_id, s.binding, s.topic, s.target_node_id, s.pauses > 0 as trial \
             from app_event_subscriptions s where s.tenant_id = $1 and s.id = $2 \
               and s.state = 'active' \
               and (s.paused_until is null or s.paused_until <= clock_timestamp()) \
               and (select count(*) from app_event_deliveries l \
                    where l.tenant_id = $1 and l.state = 'leased') < $3 \
               and not exists (select 1 from app_event_deliveries l where l.tenant_id = $1 \
                    and l.subscription_id = s.id and l.state = 'leased') \
             for no key update of s skip locked",
        )
        .bind(tenant)
        .bind(subscription)
        .bind(i64::from(round.tenant_leases))
        .fetch_optional(&mut *tx)
        .await?;
        let Some(sub) = sub else {
            return Ok(Next::Nothing);
        };
        let trial: bool = sub.try_get("trial")?;
        // A trial takes the event whose last try is the oldest, so one bad event is not each trial.
        let which = if trial {
            "select d.id from app_event_deliveries d where d.tenant_id = $1 \
             and d.subscription_id = $2 and d.state = 'waiting' \
             order by d.last_try nulls first, d.queued_at, d.id limit 1"
        } else {
            "select d.id from app_event_deliveries d where d.tenant_id = $1 \
             and d.subscription_id = $2 and d.state = 'waiting' \
             and d.next_try <= statement_timestamp() order by d.next_try, d.id limit 1"
        };
        let take = format!(
            "update app_event_deliveries set state = 'leased', claim_id = $3, trial = $4, \
                    lease_until = clock_timestamp() + make_interval(secs => $5) \
             where tenant_id = $1 and id = ({which} for update skip locked) and state = 'waiting' \
             returning id, attempts, replay, event_id is null or exists (select 1 \
                 from app_events e join app_event_subscriptions b on b.tenant_id = $1 and b.id = $2 \
                 where e.tenant_id = $1 and e.id = event_id and e.scope = any(b.scopes)) as held"
        );
        let claim = Uuid::now_v7();
        let taken = sqlx::query(sqlx::AssertSqlSafe(take))
            .bind(tenant)
            .bind(subscription)
            .bind(claim)
            .bind(trial)
            .bind(secs(round.lease))
            .fetch_optional(&mut *tx)
            .await?;
        let Some(taken) = taken else {
            return Ok(Next::Nothing);
        };
        let lease = Lease {
            tenant,
            subscription,
            delivery: taken.try_get("id")?,
            claim,
        };
        if !taken.try_get::<bool, _>("held")? {
            // The binding lost the scope of this event.
            if let Some(mut locked) = lock_subscription(&mut tx, tenant, subscription).await? {
                let ended = Outcome::SubscriptionEnded;
                end_try(&mut tx, &lease, &mut locked, ended, false).await?;
            }
            tx.commit().await?;
            return Ok(Next::Lost);
        }
        tx.commit().await?;
        Ok(Next::Claimed(Claimed {
            lease,
            app: sub.try_get("app_node_id")?,
            binding: sub.try_get("binding")?,
            topic: sub.try_get("topic")?,
            target: sub.try_get("target_node_id")?,
            attempts: unsigned(&taken, "attempts")?,
            trial,
            replay: taken.try_get("replay")?,
        }))
    }

    /// Chooses the oldest settled events until they free `need` bytes, there are no more, or they
    /// have about [`BATCH`] rows. It changes nothing.
    async fn choose_room(
        tx: &mut Tx,
        tenant: TenantId,
        need: i64,
        now: OffsetDateTime,
    ) -> Result<Chosen> {
        let mut chosen = Chosen::default();
        let mut touched = 0;
        let mut after = (OffsetDateTime::UNIX_EPOCH, Uuid::nil());
        loop {
            let rows = sqlx::query(
                "select e.id, e.bytes, e.published_at, \
                        e.key_hash is not null and e.published_at > $2 as keep, \
                        (select count(*) from app_event_deliveries d \
                         where d.tenant_id = $1 and d.event_id = e.id) as deliveries \
                 from app_events e \
                 where e.tenant_id = $1 and e.open = 0 and e.content is not null \
                   and (e.published_at, e.id) > ($4, $5) \
                 order by e.published_at, e.id limit $3",
            )
            .bind(tenant)
            .bind(now - KEY_KEPT)
            .bind(ROOM_STEP)
            .bind(after.0)
            .bind(after.1)
            .fetch_all(&mut **tx)
            .await?;
            for row in &rows {
                if chosen.freed >= need {
                    return Ok(chosen);
                }
                if touched >= i64::from(BATCH) {
                    chosen.more = true;
                    return Ok(chosen);
                }
                let id: Uuid = row.try_get("id")?;
                let keep: bool = row.try_get("keep")?;
                let deliveries: i64 = row.try_get("deliveries")?;
                touched += deliveries + 1;
                chosen.freed += i64::from(row.try_get::<i32, _>("bytes")?)
                    + ROW_BYTES * (deliveries + i64::from(!keep));
                let list = if keep {
                    &mut chosen.keep
                } else {
                    &mut chosen.go
                };
                list.push(id);
                after = (row.try_get("published_at")?, id);
            }
            if rows.len() < ROOM_STEP as usize {
                return Ok(chosen);
            }
        }
    }

    /// Removes what was chosen: the deliveries, the events, and only the content of an event whose
    /// idempotency key is still needed.
    async fn remove(tx: &mut Tx, tenant: TenantId, chosen: &Chosen) -> Result<()> {
        let all: Vec<Uuid> = chosen.keep.iter().chain(&chosen.go).copied().collect();
        sqlx::query("delete from app_event_deliveries where tenant_id = $1 and event_id = any($2)")
            .bind(tenant)
            .bind(&all)
            .execute(&mut **tx)
            .await?;
        sqlx::query("delete from app_events where tenant_id = $1 and id = any($2)")
            .bind(tenant)
            .bind(&chosen.go)
            .execute(&mut **tx)
            .await?;
        sqlx::query(
            "update app_events set content = null, bytes = 0 \
             where tenant_id = $1 and id = any($2)",
        )
        .bind(tenant)
        .bind(&chosen.keep)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// The next jobs of erasure after `after`, the oldest first: home tenant, person, whether for all
    /// tenants, how far, generation.
    async fn erasure_jobs(&self, after: Option<i64>) -> Result<Vec<ErasureJob>> {
        let mut tx = self.system().await?;
        let rows = sqlx::query_as(
            "select tenant_id, user_id, all_tenants, after_tenant, generation \
             from app_event_erasure_jobs where $1::bigint is null or generation > $1 \
             order by generation limit 64",
        )
        .bind(after)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// The newest job.
    async fn last_erasure_job(&self) -> Result<Option<i64>> {
        let mut tx = self.system().await?;
        let last = sqlx::query_scalar("select max(generation) from app_event_erasure_jobs")
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(last)
    }

    /// Puts a job that failed at the end of the queue. It goes on from where it was.
    async fn requeue(&self, job: &ErasureJob) -> Result<()> {
        let mut tx = self.tenant(job.0).await?;
        sqlx::query(
            "update app_event_erasure_jobs set generation = default where tenant_id = $1 \
             and user_id = $2 and all_tenants = $3 and generation = $4",
        )
        .bind(job.0)
        .bind(job.1)
        .bind(job.2)
        .bind(job.4)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn erase_whole_person(&self, tenant: TenantId, user: UserId) -> Result<()> {
        while self.erase_person(tenant, user, BATCH).await? >= BATCH {}
        Ok(())
    }

    /// Goes on with one job. Whether it is finished.
    pub(super) async fn erase_job(&self, job: &ErasureJob, budget: &mut u32) -> Result<bool> {
        let &(home, user, all, after, generation) = job;
        let mut after = after;
        loop {
            if *budget == 0 {
                return Ok(false);
            }
            *budget -= 1;
            let target = if all {
                let mut tx = self.system().await?;
                let next: Option<TenantId> = sqlx::query_scalar(
                    "select id from tenants where $1::uuid is null or id > $1 order by id limit 1",
                )
                .bind(after)
                .fetch_optional(&mut *tx)
                .await?;
                tx.commit().await?;
                next
            } else {
                Some(home)
            };
            if let Some(target) = target {
                self.erase_whole_person(target, user).await?;
            }
            // A job that was written again meanwhile has another generation: it starts anew. One that
            // another server moved on stays where that server left it.
            let sql = if all && target.is_some() {
                "update app_event_erasure_jobs set after_tenant = $6 where tenant_id = $1 \
                 and user_id = $2 and all_tenants = $3 and generation = $4 \
                 and after_tenant is not distinct from $5"
            } else {
                "delete from app_event_erasure_jobs where tenant_id = $1 and user_id = $2 \
                 and all_tenants = $3 and generation = $4 \
                 and after_tenant is not distinct from $5 and ($6::uuid is null or true)"
            };
            let mut tx = self.tenant(home).await?;
            let moved = sqlx::query(sql)
                .bind(home)
                .bind(user)
                .bind(all)
                .bind(generation)
                .bind(after)
                .bind(target)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            tx.commit().await?;
            if moved == 0 {
                return Ok(false);
            }
            if !all || target.is_none() {
                return Ok(true);
            }
            after = target;
        }
    }
}

pub(super) type ErasureJob = (TenantId, UserId, bool, Option<TenantId>, i64);

#[async_trait]
impl EventStore for PgEventStore {
    async fn set_subscriptions(
        &self,
        tenant: TenantId,
        app: NodeId,
        wanted: &[WantedSubscription],
    ) -> Result<u32> {
        let mut tx = self.tenant(tenant).await?;
        // The syncs of one app take turns, and a purge waits.
        let found: Option<i32> = sqlx::query_scalar(
            "select 1 from apps where tenant_id = $1 and node_id = $2 for no key update",
        )
        .bind(tenant)
        .bind(app)
        .fetch_optional(&mut *tx)
        .await?;
        if found.is_none() {
            return Ok(0);
        }
        let publishers: Vec<NodeId> = wanted
            .iter()
            .filter(|w| matches!(w.source, EventSource::App { .. }))
            .map(|w| w.source.target())
            .collect();
        let there: Vec<NodeId> = sqlx::query_scalar(
            "select node_id from apps where tenant_id = $1 and node_id = any($2) \
             order by node_id for key share",
        )
        .bind(tenant)
        .bind(&publishers)
        .fetch_all(&mut *tx)
        .await?;
        let rows = sqlx::query(
            "select id, binding, topic, target_node_id, api from app_event_subscriptions \
             where tenant_id = $1 and app_node_id = $2 order by id for no key update",
        )
        .bind(tenant)
        .bind(app)
        .fetch_all(&mut *tx)
        .await?;
        let mut active: Vec<Uuid> = Vec::new();
        for w in wanted {
            let (binding, topic, target, api) = w.key();
            let (source, scopes): (&str, &[String]) = match &w.source {
                EventSource::App { app, scopes, .. } if there.contains(app) => ("app", scopes),
                EventSource::App { .. } => continue,
                EventSource::Node(_) => ("node", &[]),
            };
            let mut old = None;
            for row in &rows {
                let key: (String, String, NodeId, Option<String>) = (
                    row.try_get("binding")?,
                    row.try_get("topic")?,
                    row.try_get("target_node_id")?,
                    row.try_get("api")?,
                );
                if (key.0.as_str(), key.1.as_str(), key.2, key.3.as_deref())
                    == (binding, topic, target, api)
                {
                    old = Some(row.try_get::<Uuid, _>("id")?);
                }
            }
            let id = old.unwrap_or_else(Uuid::now_v7);
            if active.contains(&id) {
                continue;
            }
            active.push(id);
            if old.is_some() {
                // The right sides see the row as it was: only an ended one starts anew.
                sqlx::query(
                    "update app_event_subscriptions s set scopes = $3, state = 'active', \
                            ended_at = null, \
                            active_since = case when s.state = 'ended' then clock_timestamp() \
                                else s.active_since end, \
                            failed_events = case when s.state = 'ended' then '{}' \
                                else s.failed_events end, \
                            pauses = case when s.state = 'ended' then 0 else s.pauses end, \
                            looks = case when s.state = 'ended' then 0 else s.looks end, \
                            paused_until = case when s.state = 'ended' then null \
                                else s.paused_until end, \
                            last_seq = case when s.state = 'ended' and s.source = 'node' \
                                then coalesce((select c.last_seq from journal_counters c \
                                     where c.tenant_id = $1), 0) \
                                else s.last_seq end \
                     where s.tenant_id = $1 and s.id = $2",
                )
                .bind(tenant)
                .bind(id)
                .bind(scopes)
                .execute(&mut *tx)
                .await?;
                continue;
            }
            sqlx::query(
                "insert into app_event_subscriptions (tenant_id, id, app_node_id, binding, topic, \
                        source, target_node_id, api, scopes, last_seq) \
                 values ($1, $2, $3, $4, $5, $6, $7, $8, $9, case when $6 = 'node' then \
                     coalesce((select last_seq from journal_counters where tenant_id = $1), 0) end)",
            )
            .bind(tenant)
            .bind(id)
            .bind(app)
            .bind(binding)
            .bind(topic)
            .bind(source)
            .bind(target)
            .bind(api)
            .bind(scopes)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "update app_event_subscriptions set state = 'ended', ended_at = clock_timestamp() \
             where tenant_id = $1 and app_node_id = $2 and state = 'active' and id <> all($3)",
        )
        .bind(tenant)
        .bind(app)
        .bind(&active)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(active.len() as u32)
    }

    async fn keep_subscriptions(
        &self,
        tenant: TenantId,
        app: NodeId,
        held: &[HeldBinding],
    ) -> Result<u32> {
        let mut tx = self.tenant(tenant).await?;
        // In turns with `set_subscriptions`.
        sqlx::query("select 1 from apps where tenant_id = $1 and node_id = $2 for no key update")
            .bind(tenant)
            .bind(app)
            .execute(&mut *tx)
            .await?;
        let rows = sqlx::query(
            "select id, app_node_id, binding, topic, target_node_id, api, scopes \
             from app_event_subscriptions where tenant_id = $1 and app_node_id = $2 \
               and state = 'active' order by id for no key update",
        )
        .bind(tenant)
        .bind(app)
        .fetch_all(&mut *tx)
        .await?;
        let mut changed = 0;
        for row in &rows {
            let (_, sub) = subscription_of(row)?;
            let left = sub.still_held(held);
            if left.as_deref() == Some(sub.source.scopes()) {
                continue;
            }
            sqlx::query(
                "update app_event_subscriptions set scopes = coalesce($3, scopes), \
                        state = case when $3 is null then 'ended' else state end, \
                        ended_at = case when $3 is null then clock_timestamp() end \
                 where tenant_id = $1 and id = $2",
            )
            .bind(tenant)
            .bind(row.try_get::<Uuid, _>("id")?)
            .bind(left)
            .execute(&mut *tx)
            .await?;
            changed += 1;
        }
        tx.commit().await?;
        Ok(changed)
    }

    async fn subscriptions(
        &self,
        tenant: TenantId,
        of: SubscriptionsOf,
    ) -> Result<Vec<(NodeId, WantedSubscription)>> {
        let (receiver, publisher) = match of {
            SubscriptionsOf::Receiver(app) => (Some(app), None),
            SubscriptionsOf::Publisher(app) => (None, Some(app)),
        };
        let mut tx = self.tenant(tenant).await?;
        let rows = sqlx::query(
            "select app_node_id, binding, topic, target_node_id, api, scopes \
             from app_event_subscriptions s where s.tenant_id = $1 and s.state = 'active' \
               and (s.app_node_id = $2 or s.target_app_id = $3) order by s.id",
        )
        .bind(tenant)
        .bind(receiver)
        .bind(publisher)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(subscription_of).collect()
    }

    async fn subscribed_apps(
        &self,
        tenant: TenantId,
        after: Option<NodeId>,
        limit: u32,
    ) -> Result<Vec<NodeId>> {
        let mut tx = self.tenant(tenant).await?;
        let apps = sqlx::query_scalar(
            "select distinct app_node_id from app_event_subscriptions \
             where tenant_id = $1 and ($2::uuid is null or app_node_id > $2) \
               and state = 'active' order by app_node_id limit $3",
        )
        .bind(tenant)
        .bind(after)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(apps)
    }

    async fn publish(&self, e: &NewEvent, limits: &EventLimits) -> Result<Published> {
        let cap = limits.bytes(self.total().await?);
        let mut tx = self.tenant(e.tenant).await?;
        let found: Option<i32> = sqlx::query_scalar(
            "select 1 from apps where tenant_id = $1 and node_id = $2 for key share",
        )
        .bind(e.tenant)
        .bind(e.app)
        .fetch_optional(&mut *tx)
        .await?;
        if found.is_none() {
            return Ok(Published::NoApp);
        }
        let (stored, window, now) = lock_usage(&mut tx, e.tenant).await?;
        let rate: Option<(OffsetDateTime, i32)> = sqlx::query_as(
            "select window_at, window_count from app_event_rates \
             where tenant_id = $1 and app_node_id = $2",
        )
        .bind(e.tenant)
        .bind(e.app)
        .fetch_optional(&mut *tx)
        .await?;
        let rate = rate.map_or((OffsetDateTime::UNIX_EPOCH, 0), |(at, n)| (at, n as u32));
        let (window, rate) = match (
            count(window, limits.tenant_rate, now),
            count(rate, limits.app_rate, now),
        ) {
            (Ok(w), Ok(r)) => (w, r),
            (a, b) => {
                let wait = a.err().unwrap_or_default().max(b.err().unwrap_or_default());
                return Ok(Published::RateLimited(wait));
            }
        };

        let mut answer = Published::Accepted {
            event: e.id,
            subscribers: 0,
            repeated: false,
        };
        let mut added = 0;
        let same =
            match &e.key_hash {
                None => None,
                Some(key) => sqlx::query(
                    "select id, content_hash = $4 as same, subscribers, published_at <= $5 as old \
                     from app_events where tenant_id = $1 and source_app_id = $2 and key_hash = $3",
                )
                .bind(e.tenant)
                .bind(e.app)
                .bind(key.as_slice())
                .bind(e.content_hash.as_slice())
                .bind(now - KEY_KEPT)
                .fetch_optional(&mut *tx)
                .await?,
            };
        let mut fresh = true;
        let mut old_key = None;
        if let Some(row) = same {
            let id: Uuid = row.try_get("id")?;
            if row.try_get("old")? {
                // Its row is locked only after the subscriptions.
                old_key = Some(id);
            } else if row.try_get("same")? {
                answer = Published::Accepted {
                    event: id,
                    subscribers: unsigned(&row, "subscribers")?,
                    repeated: true,
                };
                fresh = false;
            } else {
                return Ok(Published::KeyReused);
            }
        }
        // The last part of a pattern is `*`, and more must follow its dot.
        let subs: Vec<(Uuid, i32)> = if fresh {
            sqlx::query_as(
                "select id, waiting from app_event_subscriptions \
                 where tenant_id = $1 and target_app_id = $2 and state = 'active' \
                   and $4 = any(scopes) \
                   and (topic = $3 or (right(topic, 2) = '.*' \
                        and starts_with($3, left(topic, -1)) \
                        and length($3) >= length(topic))) \
                 order by id limit $5 for no key update",
            )
            .bind(e.tenant)
            .bind(e.app)
            .bind(&e.topic)
            .bind(&e.scope)
            .bind(i64::from(limits.fanout) + 1)
            .fetch_all(&mut *tx)
            .await?
        } else {
            Vec::new()
        };
        if subs.len() > limits.fanout as usize {
            return Ok(Published::TooManySubscribers);
        }
        if !subs.is_empty() {
            let cost = e.content.len() as i64 + ROW_BYTES * (1 + subs.len() as i64);
            let need = stored + cost - cap;
            let mut freed = 0;
            if need > 0 {
                let chosen = Self::choose_room(&mut tx, e.tenant, need, now).await?;
                freed = chosen.freed;
                match room(need, cost, freed, chosen.more) {
                    Room::Full => return Ok(Published::StorageFull),
                    Room::Store => Self::remove(&mut tx, e.tenant, &chosen).await?,
                    Room::MakeMore => {
                        Self::remove(&mut tx, e.tenant, &chosen).await?;
                        free_bytes(&mut tx, e.tenant, freed).await?;
                        tx.commit().await?;
                        return Ok(Published::MakingRoom);
                    }
                }
            }
            added = cost - freed;
            let person = match e.on_behalf_of {
                None => None,
                Some(person) => {
                    // The pass of an erasure holds the usage row too: it is done and its mark is
                    // seen here, or it comes later and finds this event.
                    let erased: bool = sqlx::query_scalar(
                        "select exists (select 1 from app_event_erased_people \
                         where tenant_id = $1 and user_id = $2 and erased_at > $3)",
                    )
                    .bind(e.tenant)
                    .bind(person)
                    .bind(now - ERASED_KEPT)
                    .fetch_one(&mut *tx)
                    .await?;
                    (!erased).then_some(person)
                }
            };
            if let Some(id) = old_key {
                sqlx::query(
                    "update app_events set key_hash = null where tenant_id = $1 and id = $2",
                )
                .bind(e.tenant)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            }
            // `published_at` is read after the locks of the subscriptions, so it is later than the start of
            // their bindings (`apps::events::delivery` compares the two).
            sqlx::query(
                "insert into app_events (tenant_id, id, source_app_id, topic, scope, on_behalf_of, \
                        trace, content, bytes, key_hash, content_hash, subscribers, open, \
                        published_at) \
                 values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $12, clock_timestamp())",
            )
            .bind(e.tenant)
            .bind(e.id)
            .bind(e.app)
            .bind(&e.topic)
            .bind(&e.scope)
            .bind(person)
            .bind(&e.trace)
            .bind(&e.content)
            .bind(e.content.len() as i32)
            .bind(e.key_hash.as_ref().map(|k| k.as_slice()))
            .bind(e.content_hash.as_slice())
            .bind(subs.len() as i32)
            .execute(&mut *tx)
            .await?;
            let full = |waiting: i32| i64::from(waiting) >= i64::from(limits.waiting);
            sqlx::query(
                "insert into app_event_deliveries (tenant_id, id, subscription_id, event_id, state, \
                        reason, next_try, queued_at, finished_at) \
                 select $1, x.id, x.sub, $4, case when x.is_full then 'dead' else 'waiting' end, \
                        case when x.is_full then 'backlog_full' end, $6, clock_timestamp(), \
                        case when x.is_full then $6 end \
                 from unnest($2::uuid[], $3::uuid[], $5::bool[]) as x (id, sub, is_full)",
            )
            .bind(e.tenant)
            .bind(subs.iter().map(|_| Uuid::now_v7()).collect::<Vec<_>>())
            .bind(subs.iter().map(|s| s.0).collect::<Vec<_>>())
            .bind(e.id)
            .bind(subs.iter().map(|s| full(s.1)).collect::<Vec<_>>())
            .bind(now)
            .execute(&mut *tx)
            .await?;
            let waits: Vec<Uuid> = subs.iter().filter(|s| !full(s.1)).map(|s| s.0).collect();
            sqlx::query(
                "update app_event_subscriptions set waiting = waiting + 1 \
                 where tenant_id = $1 and id = any($2)",
            )
            .bind(e.tenant)
            .bind(waits)
            .execute(&mut *tx)
            .await?;
            if e.on_behalf_of.is_some() {
                let (ctx, entry) = audit_entry(e, person, subs.len() as u32);
                crate::audit::postgres::record_in(&mut tx, &ctx, entry).await?;
            }
            answer = Published::Accepted {
                event: e.id,
                subscribers: subs.len() as u32,
                repeated: false,
            };
        }
        sqlx::query(
            "insert into app_event_rates (tenant_id, app_node_id, window_at, window_count) \
             values ($1, $2, $3, $4) on conflict (tenant_id, app_node_id) \
             do update set window_at = excluded.window_at, window_count = excluded.window_count",
        )
        .bind(e.tenant)
        .bind(e.app)
        .bind(rate.0)
        .bind(rate.1 as i32)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "update app_event_usage set stored_bytes = stored_bytes + $2, window_at = $3, \
                    window_count = $4 where tenant_id = $1",
        )
        .bind(e.tenant)
        .bind(added)
        .bind(window.0)
        .bind(window.1 as i32)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        warn_when_filling(e.tenant, stored, stored + added, cap);
        Ok(answer)
    }

    async fn claim(&self, round: &ClaimRound) -> Result<(Vec<Claimed>, Option<TenantId>)> {
        let began = Instant::now();
        self.release_expired(began).await?;
        let mut tx = self.system().await?;
        let rows: Vec<(TenantId, Option<Uuid>)> = sqlx::query_as(DUE_SQL)
            .bind(round.after)
            .bind(TENANTS_PER_ROUND)
            .bind(i64::from(round.tenant_leases))
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        let mut tenants: Vec<TenantId> = rows.iter().map(|r| r.0).collect();
        tenants.dedup();
        let more = tenants.len() >= TENANTS_PER_ROUND as usize;
        let visited = tenants.last().copied().filter(|_| more);
        let due = rows
            .into_iter()
            .filter_map(|(t, s)| Some((t, s?)))
            .collect();
        let (due, mut next) = in_turns(due, round.limit as usize, visited);
        let mut out = Vec::new();
        for (i, &(tenant, subscription)) in due.iter().enumerate() {
            if i > 0 && began.elapsed() >= CLAIM_TIME {
                self.counters.claim_failed();
                next = cut_at(&due, i, next);
                break;
            }
            match self.claim_one(tenant, subscription, round).await {
                Ok(claimed) => out.extend(claimed),
                // What is leased already must reach the caller.
                Err(e) => {
                    self.counters.claim_failed();
                    let error = crate::providers::store::error_text(&e);
                    tracing::warn!(%tenant, error = %error, "an app event was not claimed; the next round tries again");
                }
            }
        }
        Ok((out, next))
    }

    async fn held(&self, lease: &Lease) -> Result<Option<Held>> {
        let mut tx = self.tenant(lease.tenant).await?;
        let row = sqlx::query(
            "select s.app_node_id, s.binding, s.topic, s.target_node_id, s.source, s.api, s.scopes, \
                    s.state = 'active' as active, d.attempts, d.replay, \
                    d.started_at is not null as started, \
                    d.lease_until <= clock_timestamp() as expired, \
                    e.id as event_id, e.source_app_id, e.topic as event_topic, e.scope as event_scope, \
                    e.published_at \
             from app_event_deliveries d \
             join app_event_subscriptions s on s.tenant_id = $1 and s.id = d.subscription_id \
             left join app_events e on e.tenant_id = $1 and e.id = d.event_id \
             where d.tenant_id = $1 and d.id = $2 and d.subscription_id = $3 and d.claim_id = $4 \
               and d.state = 'leased'",
        )
        .bind(lease.tenant)
        .bind(lease.delivery)
        .bind(lease.subscription)
        .bind(lease.claim)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let (app, subscription) = subscription_of(&row)?;
        let event = match row.try_get::<Option<Uuid>, _>("event_id")? {
            None => None,
            Some(id) => Some(HeldEvent {
                id,
                app: row.try_get("source_app_id")?,
                topic: row.try_get("event_topic")?,
                scope: row.try_get("event_scope")?,
                published_at: row.try_get("published_at")?,
            }),
        };
        Ok(Some(Held {
            app,
            subscription,
            active: row.try_get("active")?,
            attempts: unsigned(&row, "attempts")?,
            replay: row.try_get("replay")?,
            started: row.try_get("started")?,
            expired: row.try_get("expired")?,
            event,
        }))
    }

    async fn start(&self, lease: &Lease, extend: Duration) -> Result<Option<Item>> {
        let mut tx = self.tenant(lease.tenant).await?;
        let started: Option<(Option<Uuid>, Option<i64>)> = sqlx::query_as(
            "update app_event_deliveries d set started_at = clock_timestamp(), \
                    lease_until = clock_timestamp() + make_interval(secs => $5) \
             where d.tenant_id = $1 and d.id = $2 and d.subscription_id = $3 and d.claim_id = $4 \
               and d.state = 'leased' and d.started_at is null \
               and d.lease_until > clock_timestamp() \
               and exists (select 1 from app_event_subscriptions s where s.tenant_id = $1 \
                    and s.id = $3 and s.state = 'active') \
               and (d.event_id is null or exists (select 1 from app_events e \
                    join app_event_subscriptions b on b.tenant_id = $1 and b.id = $3 \
                    where e.tenant_id = $1 and e.id = d.event_id and e.scope = any(b.scopes))) \
             returning d.event_id, d.seq",
        )
        .bind(lease.tenant)
        .bind(lease.delivery)
        .bind(lease.subscription)
        .bind(lease.claim)
        .bind(secs(extend))
        .fetch_optional(&mut *tx)
        .await?;
        let item = match started {
            None => return Ok(None),
            Some((_, Some(seq))) => Item::Journal(seq),
            Some((event, None)) => {
                let row = sqlx::query(
                    "select id, source_app_id, topic, scope, on_behalf_of, trace, published_at, \
                            content from app_events where tenant_id = $1 and id = $2",
                )
                .bind(lease.tenant)
                .bind(event)
                .fetch_one(&mut *tx)
                .await?;
                Item::Event(event_of(&row)?)
            }
        };
        tx.commit().await?;
        Ok(Some(item))
    }

    async fn done(&self, lease: &Lease, outcome: Outcome) -> Result<Option<Done>> {
        let mut tx = self.tenant(lease.tenant).await?;
        let sub = lock_subscription(&mut tx, lease.tenant, lease.subscription).await?;
        let Some(mut sub) = sub else {
            return Ok(None);
        };
        let ended = end_try(&mut tx, lease, &mut sub, outcome, false).await?;
        let Some((state, paused)) = ended else {
            return Ok(None);
        };
        let more: bool = sqlx::query_scalar(concat!(
            "select exists (select 1 from app_event_subscriptions s \
             where s.tenant_id = $1 and s.id = $2 and s.state = 'active' \
               and (s.paused_until is null or s.paused_until <= statement_timestamp()) \
               and exists (",
            due_delivery!(),
            "))"
        ))
        .bind(lease.tenant)
        .bind(lease.subscription)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(Done {
            state,
            more,
            paused,
        }))
    }

    async fn clean(&self, tenant: TenantId, limit: u32) -> Result<u32> {
        let mut tx = self.tenant(tenant).await?;
        let (_, _, now) = lock_usage(&mut tx, tenant).await?;
        let mut left = i64::from(limit);

        // 1. Deliveries that waited too long. Their subscriptions are locked first.
        let subs: Vec<Uuid> = sqlx::query_scalar(
            "select distinct subscription_id from (select subscription_id \
             from app_event_deliveries where tenant_id = $1 and state = 'waiting' \
               and queued_at <= $2 order by queued_at limit $3) x",
        )
        .bind(tenant)
        .bind(now - EVENT_KEPT)
        .bind(left)
        .fetch_all(&mut *tx)
        .await?;
        if !subs.is_empty() {
            sqlx::query(
                "select 1 from app_event_subscriptions where tenant_id = $1 and id = any($2) \
                 order by id for no key update",
            )
            .bind(tenant)
            .bind(&subs)
            .execute(&mut *tx)
            .await?;
            let died: Vec<Uuid> = sqlx::query_scalar(
                "update app_event_deliveries d set state = 'dead', finished_at = $4, \
                        reason = case when s.state = 'ended' then 'subscription_ended' \
                            else 'expired' end \
                 from app_event_subscriptions s \
                 where d.tenant_id = $1 and s.tenant_id = $1 and s.id = d.subscription_id \
                   and d.state = 'waiting' and d.id in (select id from app_event_deliveries \
                       where tenant_id = $1 and state = 'waiting' and queued_at <= $2 \
                         and subscription_id = any($3) order by queued_at limit $5) \
                 returning d.subscription_id",
            )
            .bind(tenant)
            .bind(now - EVENT_KEPT)
            .bind(&subs)
            .bind(now)
            .bind(left)
            .fetch_all(&mut *tx)
            .await?;
            left -= died.len() as i64;
            sqlx::query(
                "update app_event_subscriptions s set waiting = s.waiting - c.n \
                 from (select id, count(*)::int as n from unnest($2::uuid[]) as x (id) \
                       group by id) c \
                 where s.tenant_id = $1 and s.id = c.id",
            )
            .bind(tenant)
            .bind(died)
            .execute(&mut *tx)
            .await?;
        }

        // 2. Old dead letters, what was dropped, and delivered places of the journal, which have no
        // event that takes them along.
        let gone: Vec<(Option<Uuid>, bool)> = sqlx::query_as(
            "delete from app_event_deliveries where tenant_id = $1 and finished_at is not null \
               and id in (select id from app_event_deliveries where tenant_id = $1 \
                   and (state in ('dead', 'dropped') or (state = 'delivered' and event_id is null)) \
                   and (state = 'dropped' or finished_at <= \
                        case state when 'dead' then $2::timestamptz else $4::timestamptz end) \
                   order by finished_at limit $3) \
             returning event_id, state = 'dead'",
        )
        .bind(tenant)
        .bind(now - DEAD_KEPT)
        .bind(left)
        .bind(now - EVENT_KEPT)
        .fetch_all(&mut *tx)
        .await?;
        left -= gone.len() as i64;
        let mut freed = ROW_BYTES * gone.len() as i64;
        let held = gone.into_iter().filter(|g| g.1).filter_map(|g| g.0);
        close_events(&mut tx, tenant, held.collect()).await?;

        // 3. Settled events that are old enough: their deliveries, then those without any.
        let old: Vec<Uuid> = sqlx::query_scalar(
            "select id from ((select id from app_events where tenant_id = $1 and open = 0 \
                and content is not null and published_at <= $2 order by published_at, id limit $4) \
             union all \
             (select id from app_events where tenant_id = $1 and open = 0 \
                and content is null and published_at <= $3 order by published_at limit $4)) x \
             limit $4",
        )
        .bind(tenant)
        .bind(now - EVENT_KEPT)
        .bind(now - KEY_KEPT)
        .bind(left)
        .fetch_all(&mut *tx)
        .await?;
        if !old.is_empty() {
            let n = sqlx::query(
                "delete from app_event_deliveries where tenant_id = $1 and id in ( \
                     select d.id from app_event_deliveries d where d.tenant_id = $1 \
                     and d.event_id = any($2) limit $3)",
            )
            .bind(tenant)
            .bind(&old)
            .bind(left)
            .execute(&mut *tx)
            .await?
            .rows_affected() as i64;
            left -= n;
            freed += ROW_BYTES * n;
            let events: Vec<i32> = sqlx::query_scalar(
                "delete from app_events e where e.tenant_id = $1 and e.open = 0 and e.id in ( \
                     select x.id from unnest($2::uuid[]) as x (id) \
                     where not exists (select 1 from app_event_deliveries d \
                        where d.tenant_id = $1 and d.event_id = x.id) limit $3) returning e.bytes",
            )
            .bind(tenant)
            .bind(&old)
            .bind(left)
            .fetch_all(&mut *tx)
            .await?;
            left -= events.len() as i64;
            freed += events
                .iter()
                .map(|b| ROW_BYTES + i64::from(*b))
                .sum::<i64>();
        }
        free_bytes(&mut tx, tenant, freed).await?;

        // 4. Subscriptions that ended long ago. Locked ones wait for the next round.
        left -= sqlx::query(
            "delete from app_event_subscriptions where tenant_id = $1 and id in ( \
                 select s.id from app_event_subscriptions s where s.tenant_id = $1 \
                   and s.state = 'ended' and s.ended_at <= $2 \
                   and not exists (select 1 from app_event_deliveries d \
                        where d.tenant_id = $1 and d.subscription_id = s.id) \
                 limit $3 for update skip locked)",
        )
        .bind(tenant)
        .bind(now - EVENT_KEPT)
        .bind(left.max(0))
        .execute(&mut *tx)
        .await?
        .rows_affected() as i64;
        tx.commit().await?;
        Ok(u32::try_from(i64::from(limit) - left).unwrap_or(0))
    }

    async fn stored_tenants(&self, after: Option<TenantId>, limit: u32) -> Result<Vec<TenantId>> {
        let mut tx = self.system().await?;
        let tenants = sqlx::query_scalar(
            "select t.id from tenants t where ($1::uuid is null or t.id > $1) \
               and (exists (select 1 from app_event_usage u \
                        where u.tenant_id = t.id and u.stored_bytes > 0) \
                    or exists (select 1 from app_event_subscriptions s where s.tenant_id = t.id)) \
             order by t.id limit $2",
        )
        .bind(after)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(tenants)
    }

    async fn purge_app(&self, tenant: TenantId, app: NodeId, limit: u32) -> Result<u32> {
        let mut tx = self.tenant(tenant).await?;
        lock_usage(&mut tx, tenant).await?;
        let mut left = i64::from(limit);
        // Every event of the app went to subscriptions that name it as their target. No new
        // delivery comes to an ended subscription.
        let subs: Vec<Uuid> = sqlx::query_scalar(
            "select id from app_event_subscriptions where tenant_id = $1 \
               and (app_node_id = $2 or target_app_id = $2 or target_node_id = $2) \
             order by id limit $3 for no key update",
        )
        .bind(tenant)
        .bind(app)
        .bind(left)
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query(
            "update app_event_subscriptions set state = 'ended', ended_at = clock_timestamp() \
             where tenant_id = $1 and id = any($2) and state = 'active'",
        )
        .bind(tenant)
        .bind(&subs)
        .execute(&mut *tx)
        .await?;
        let gone: Vec<(Option<Uuid>, Uuid, String)> = sqlx::query_as(
            "delete from app_event_deliveries where tenant_id = $1 and id in ( \
                 select id from app_event_deliveries where tenant_id = $1 \
                 and subscription_id = any($2) limit $3) \
             returning event_id, subscription_id, state",
        )
        .bind(tenant)
        .bind(&subs)
        .bind(left)
        .fetch_all(&mut *tx)
        .await?;
        left -= gone.len() as i64;
        let mut freed = ROW_BYTES * gone.len() as i64;
        let (mut held, mut waiting) = (Vec::new(), Vec::new());
        for (event, sub, state) in gone {
            let state = DeliveryState::parse(&state)?;
            if state.holds_event() {
                held.extend(event);
            }
            if matches!(state, DeliveryState::Waiting | DeliveryState::Leased) {
                waiting.push(sub);
            }
        }
        close_events(&mut tx, tenant, held).await?;
        sqlx::query(
            "update app_event_subscriptions s set waiting = s.waiting - c.n \
             from (select id, count(*)::int as n from unnest($2::uuid[]) as x (id) group by id) c \
             where s.tenant_id = $1 and s.id = c.id",
        )
        .bind(tenant)
        .bind(waiting)
        .execute(&mut *tx)
        .await?;
        left -= sqlx::query(
            "delete from app_event_subscriptions s where s.tenant_id = $1 and s.id in ( \
                 select x.id from unnest($2::uuid[]) as x (id) \
                 where not exists (select 1 from app_event_deliveries d \
                     where d.tenant_id = $1 and d.subscription_id = x.id) limit $3)",
        )
        .bind(tenant)
        .bind(&subs)
        .bind(left)
        .execute(&mut *tx)
        .await?
        .rows_affected() as i64;
        // Without a subscription to the app, none of its events has a delivery.
        if subs.is_empty() {
            let events: Vec<i32> = sqlx::query_scalar(
                "delete from app_events where tenant_id = $1 and id in ( \
                     select id from app_events where tenant_id = $1 and source_app_id = $2 \
                     limit $3) returning bytes",
            )
            .bind(tenant)
            .bind(app)
            .bind(left)
            .fetch_all(&mut *tx)
            .await?;
            left -= events.len() as i64;
            freed += events
                .iter()
                .map(|b| ROW_BYTES + i64::from(*b))
                .sum::<i64>();
            if left > 0 {
                left -= sqlx::query(
                    "delete from app_event_rates where tenant_id = $1 and app_node_id = $2",
                )
                .bind(tenant)
                .bind(app)
                .execute(&mut *tx)
                .await?
                .rows_affected() as i64;
            }
        }
        free_bytes(&mut tx, tenant, freed).await?;
        tx.commit().await?;
        Ok(u32::try_from(i64::from(limit) - left).unwrap_or(0))
    }

    async fn erase_person(&self, tenant: TenantId, user: UserId, limit: u32) -> Result<u32> {
        let mut tx = self.tenant(tenant).await?;
        lock_usage(&mut tx, tenant).await?;
        sqlx::query(
            "insert into app_event_erased_people (tenant_id, user_id) values ($1, $2) \
             on conflict (tenant_id, user_id) do update set erased_at = clock_timestamp()",
        )
        .bind(tenant)
        .bind(user)
        .execute(&mut *tx)
        .await?;
        let done = sqlx::query(
            "update app_events set on_behalf_of = null where tenant_id = $1 and id in ( \
                 select id from app_events where tenant_id = $1 and on_behalf_of = $2 limit $3)",
        )
        .bind(tenant)
        .bind(user)
        .bind(i64::from(limit))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected() as u32)
    }

    async fn erase_pending(&self, budget: u32) -> Result<bool> {
        let mut budget = budget;
        let mut pending = false;
        // The pass takes the jobs that are there at the start: one that failed goes to the end of the
        // queue, so that it never holds up the others, and waits for the next pass.
        let last = self.last_erasure_job().await?;
        let mut after = None;
        while budget > 0 {
            let jobs = self.erasure_jobs(after).await?;
            after = jobs.last().map(|j| j.4);
            if jobs.is_empty() {
                break;
            }
            // A newer job waits for the next pass.
            pending |= after > last;
            for job in jobs.iter().filter(|j| Some(j.4) <= last) {
                match self.erase_job(job, &mut budget).await {
                    Ok(finished) => pending |= !finished,
                    Err(e) => {
                        pending = true;
                        let error = crate::providers::store::error_text(&e);
                        tracing::warn!(tenant = %job.0, error = %error, "a person is not erased from all app events yet; it will retry");
                        self.requeue(job).await?;
                    }
                }
            }
            if after > last {
                break;
            }
        }
        pending |= budget == 0;
        let mut tx = self.system().await?;
        // The age counts for the row that goes too: an erasure may renew it while this waits for it.
        sqlx::query(
            "delete from app_event_erased_people where (tenant_id, user_id) in ( \
                 select tenant_id, user_id from app_event_erased_people \
                 where erased_at <= clock_timestamp() - make_interval(secs => $1) limit $2) \
             and erased_at <= clock_timestamp() - make_interval(secs => $1)",
        )
        .bind(secs(ERASED_KEPT))
        .bind(i64::from(BATCH))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(pending)
    }

    async fn list_subscriptions(
        &self,
        tenant: TenantId,
        app: NodeId,
        page: PageRequest,
    ) -> Result<Page<super::resend::SubscriptionRow>> {
        self.subscriptions_of(tenant, app, page).await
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
            .await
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
            .await
    }

    fn counters(&self) -> &watch::Counters {
        &self.counters
    }

    fn take_lost_tries(&self) -> Vec<LostTry> {
        std::mem::take(&mut *self.lost_tries.lock().unwrap_or_else(|e| e.into_inner()))
    }

    async fn gauges(&self) -> Result<watch::Gauges> {
        self.read_gauges().await
    }

    async fn stored(&self, tenant: TenantId) -> Result<i64> {
        let mut tx = self.tenant(tenant).await?;
        let stored: Option<i64> =
            sqlx::query_scalar("select stored_bytes from app_event_usage where tenant_id = $1")
                .bind(tenant)
                .fetch_optional(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok(stored.unwrap_or_default())
    }

    async fn stored_by_app(&self, tenant: TenantId) -> Result<Vec<(NodeId, i64)>> {
        self.read_stored_by_app(tenant).await
    }

    async fn warn_filling(&self) -> Result<u32> {
        self.mail_full_spaces().await
    }
}
