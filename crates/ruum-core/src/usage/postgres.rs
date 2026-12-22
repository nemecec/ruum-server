//! The Postgres [`UsageStore`] (migration 0047).

use super::Meter;
use super::requests::{SlotCounts, SlotHour, merge};
use super::runtime::RunUse;
use super::store::{
    BATCH_MEMORY, Batch, Counter, EventRow, Payer, RUN_MEMORY, SLOT_MEMORY, SNAPSHOT_LEASE,
    SpaceLock, StorageClaim, Suspension, Totals, UsageStore,
};
use crate::error::{Error, Result};
use crate::ids::{NodeId, TenantId};
use async_trait::async_trait;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::collections::BTreeMap;
use std::time::Duration;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

/// A write waits this long for a row that another process adds to, and runs this long at most.
/// The batch stays with the caller, who sends it again.
const LOCK_WAIT: Duration = Duration::from_secs(5);
const STATEMENT_LIMIT: Duration = Duration::from_secs(30);
/// The class of the advisory locks of [`UsageStore::lock_space`] (the second key is the space).
const SPACE_LOCK: i32 = 7_262_408;
/// The class of the locks of the cumulative counts (slots and runs) of a space: what is new is
/// read and then written.
const COUNTS_LOCK: i32 = 7_262_409;

pub struct PgUsageStore {
    pool: PgPool,
}

impl PgUsageStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn tenant_tx(&self, tenant: TenantId) -> Result<Transaction<'static, Postgres>> {
        crate::db_pool::begin_tenant_with_timeout(&self.pool, tenant, STATEMENT_LIMIT, LOCK_WAIT)
            .await
    }

    /// A transaction that holds the lock `class` of the space until it ends.
    async fn locked_tx(
        &self,
        tenant: TenantId,
        class: i32,
    ) -> Result<Transaction<'static, Postgres>> {
        let mut tx = self.tenant_tx(tenant).await?;
        sqlx::query("select pg_advisory_xact_lock($1, hashtext($2))")
            .bind(class)
            .bind(tenant.0.to_string())
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }

    /// A transaction of a platform job (row-level security lets it see every tenant).
    async fn system_tx(&self) -> Result<Transaction<'static, Postgres>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("select set_config('ruum.system', 'on', true)")
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }
}

fn meter_of(r: &PgRow) -> Result<Meter> {
    let m: String = r.try_get("meter")?;
    Meter::parse(&m).ok_or_else(|| Error::Internal(format!("unknown meter {m}")))
}

fn payer_of(r: &PgRow) -> Result<Payer> {
    let c: String = r.try_get("charged")?;
    Payer::from_columns(&c, r.try_get("actor_id")?, r.try_get("on_behalf_of")?)
        .ok_or_else(|| Error::Internal(format!("unknown payer {c}")))
}

/// Adds the sum of a row to `t`. A meter that this release does not know (a newer release wrote
/// it) is left out.
fn add_sum(t: &mut Totals, r: &PgRow) -> Result<()> {
    let m: String = r.try_get("meter")?;
    if let Some(m) = Meter::parse(&m) {
        t.add(m, r.try_get("quantity")?);
    }
    Ok(())
}

/// Adds `counters` to the rows of `tenant`. The map is sorted, so two processes lock the rows of
/// a tenant in one order.
async fn add_counters(
    tx: &mut Transaction<'static, Postgres>,
    tenant: TenantId,
    counters: &BTreeMap<Counter, i64>,
) -> Result<()> {
    let n = counters.len();
    let (mut hours, mut apps, mut meters) = (
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
    );
    let (mut charged, mut actors, mut obos, mut quantities) = (
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
        Vec::with_capacity(n),
    );
    for (c, q) in counters {
        let (kind, actor, obo) = c.payer.columns();
        hours.push(c.hour);
        apps.push(c.app.0);
        meters.push(c.meter.as_str());
        charged.push(kind);
        actors.push(actor);
        obos.push(obo);
        quantities.push(*q);
    }
    if n > 0 {
        sqlx::query(
                "insert into app_usage_hours as h \
                   (tenant_id, hour, app_node_id, meter, charged, actor_id, on_behalf_of, quantity) \
                 select $1, v.hour, v.app, v.meter, v.charged, v.actor, v.obo, v.quantity \
                 from unnest($2::timestamptz[], $3::uuid[], $4::text[], $5::text[], $6::uuid[], \
                             $7::uuid[], $8::bigint[]) with ordinality \
                   as v (hour, app, meter, charged, actor, obo, quantity, n) \
                 order by v.n \
                 on conflict (tenant_id, hour, app_node_id, meter, charged, actor_id, on_behalf_of) \
                 do update set updated_at = now(), quantity = \
                   least(h.quantity::numeric + excluded.quantity, 9223372036854775807)::bigint",
            )
            .bind(tenant)
            .bind(&hours)
            .bind(&apps)
            .bind(&meters)
            .bind(&charged)
            .bind(&actors)
            .bind(&obos)
            .bind(&quantities)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// Lowers request counters of `tenant` by the (negative) changes: requests that belong to an
/// earlier hour.
async fn take_requests(
    tx: &mut Transaction<'static, Postgres>,
    tenant: TenantId,
    changes: &BTreeMap<Counter, i64>,
) -> Result<()> {
    for (c, n) in changes {
        sqlx::query(
            "update app_usage_hours set quantity = greatest(quantity + $5, 0), \
               updated_at = now() \
             where tenant_id = $1 and hour = $2 and app_node_id = $3 and meter = $4 \
               and charged = 'app'",
        )
        .bind(tenant)
        .bind(c.hour)
        .bind(c.app.0)
        .bind(c.meter.as_str())
        .bind(*n)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

#[async_trait]
impl UsageStore for PgUsageStore {
    async fn apply(&self, batch: &Batch) -> Result<bool> {
        let mut tx = self.tenant_tx(batch.tenant).await?;
        let new = sqlx::query(
            "insert into app_usage_batches (tenant_id, id) values ($1, $2) on conflict do nothing",
        )
        .bind(batch.tenant)
        .bind(batch.id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if !new {
            return Ok(false);
        }
        add_counters(&mut tx, batch.tenant, &batch.counters).await?;
        for e in &batch.events {
            let (kind, actor, obo) = e.payer.columns();
            sqlx::query(
                "insert into app_usage_events (tenant_id, id, app_node_id, deployment_id, meter, \
                   charged, actor_id, on_behalf_of, quantity, at) \
                 values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
            )
            .bind(batch.tenant)
            .bind(e.id)
            .bind(e.app.0)
            .bind(e.deployment)
            .bind(e.meter.as_str())
            .bind(kind)
            .bind(actor)
            .bind(obo)
            .bind(e.quantity)
            .bind(e.at)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    async fn totals(
        &self,
        tenant: TenantId,
        from: OffsetDateTime,
        to: OffsetDateTime,
    ) -> Result<Totals> {
        let mut tx = self.tenant_tx(tenant).await?;
        let rows = sqlx::query(
            "select meter, least(sum(quantity), 9223372036854775807)::bigint as quantity \
             from app_usage_hours where tenant_id = $1 and hour >= $2 and hour < $3 group by meter",
        )
        .bind(tenant)
        .bind(from)
        .bind(to)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut t = Totals::default();
        for r in &rows {
            add_sum(&mut t, r)?;
        }
        Ok(t)
    }

    async fn counters(
        &self,
        tenant: TenantId,
        from: OffsetDateTime,
        to: OffsetDateTime,
    ) -> Result<Vec<(Counter, i64)>> {
        let mut tx = self.tenant_tx(tenant).await?;
        let rows = sqlx::query(
            "select hour, app_node_id, meter, charged, actor_id, on_behalf_of, quantity \
             from app_usage_hours where tenant_id = $1 and hour >= $2 and hour < $3",
        )
        .bind(tenant)
        .bind(from)
        .bind(to)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut out = rows
            .iter()
            .map(|r| {
                Ok((
                    Counter {
                        hour: r.try_get("hour")?,
                        app: NodeId(r.try_get("app_node_id")?),
                        meter: meter_of(r)?,
                        payer: payer_of(r)?,
                    },
                    r.try_get("quantity")?,
                ))
            })
            .collect::<Result<Vec<(Counter, i64)>>>()?;
        out.sort();
        Ok(out)
    }

    async fn events(&self, tenant: TenantId, app: NodeId, limit: u32) -> Result<Vec<EventRow>> {
        let mut tx = self.tenant_tx(tenant).await?;
        let rows = sqlx::query(
            "select id, app_node_id, deployment_id, meter, charged, actor_id, on_behalf_of, \
               quantity, at from app_usage_events \
             where tenant_id = $1 and app_node_id = $2 order by at desc, id desc limit $3",
        )
        .bind(tenant)
        .bind(app.0)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter()
            .map(|r| {
                Ok(EventRow {
                    id: r.try_get("id")?,
                    app: NodeId(r.try_get("app_node_id")?),
                    deployment: r.try_get("deployment_id")?,
                    meter: meter_of(r)?,
                    payer: payer_of(r)?,
                    quantity: r.try_get("quantity")?,
                    at: r.try_get("at")?,
                })
            })
            .collect()
    }

    async fn all_totals(
        &self,
        from: OffsetDateTime,
        to: OffsetDateTime,
    ) -> Result<BTreeMap<TenantId, Totals>> {
        let mut tx = self.system_tx().await?;
        let rows = sqlx::query(
            "select tenant_id, meter, least(sum(quantity), 9223372036854775807)::bigint \
               as quantity \
             from app_usage_hours where hour >= $1 and hour < $2 group by tenant_id, meter",
        )
        .bind(from)
        .bind(to)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut out: BTreeMap<TenantId, Totals> = BTreeMap::new();
        for r in &rows {
            let t: Uuid = r.try_get("tenant_id")?;
            add_sum(out.entry(TenantId(t)).or_default(), r)?;
        }
        Ok(out)
    }

    async fn add_slots(&self, tenant: TenantId, slots: &SlotCounts) -> Result<()> {
        let mut tx = self.locked_tx(tenant, COUNTS_LOCK).await?;
        let mut change: BTreeMap<Counter, i64> = BTreeMap::new();
        let all: Vec<(&SlotHour, &i64)> = slots.iter().collect();
        // The map is sorted by slot first, so the hours of a slot stand together.
        for hours in all.chunk_by(|a, b| a.0.same_slot(b.0)) {
            let Some((k, _)) = hours.first() else {
                continue;
            };
            let rows: Vec<(OffsetDateTime, i64)> = sqlx::query_as(
                "select hour, requests from app_usage_slots where tenant_id = $1 \
                 and deployment_id = $2 and gateway_id = $3 and slot_at = $4",
            )
            .bind(tenant)
            .bind(k.deployment)
            .bind(k.gateway)
            .bind(k.slot_at)
            .fetch_all(&mut *tx)
            .await?;
            let mut known: BTreeMap<OffsetDateTime, i64> = rows.into_iter().collect();
            for (hour, n) in merge(&mut known, hours.iter().map(|(k, n)| (k.hour, **n))) {
                let c = Counter {
                    hour,
                    app: k.app,
                    meter: Meter::Requests,
                    payer: Payer::App,
                };
                let v = change.entry(c).or_insert(0);
                *v = v.saturating_add(n);
            }
            let (at, counts): (Vec<OffsetDateTime>, Vec<i64>) = known.into_iter().unzip();
            sqlx::query(
                "insert into app_usage_slots \
                   (tenant_id, deployment_id, gateway_id, slot_at, hour, requests) \
                 select $1, $2, $3, $4, v.hour, v.requests \
                 from unnest($5::timestamptz[], $6::bigint[]) as v (hour, requests) \
                 on conflict (tenant_id, deployment_id, gateway_id, slot_at, hour) \
                 do update set requests = excluded.requests",
            )
            .bind(tenant)
            .bind(k.deployment)
            .bind(k.gateway)
            .bind(k.slot_at)
            .bind(&at)
            .bind(&counts)
            .execute(&mut *tx)
            .await?;
        }
        let (more, less) = change.into_iter().partition(|(_, n)| *n > 0);
        add_counters(&mut tx, tenant, &more).await?;
        take_requests(&mut tx, tenant, &less).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn add_runs(&self, tenant: TenantId, runs: &[RunUse]) -> Result<()> {
        let mut tx = self.locked_tx(tenant, COUNTS_LOCK).await?;
        let mut added: BTreeMap<Counter, i64> = BTreeMap::new();
        for r in runs {
            let counted: Option<i64> = sqlx::query_scalar(
                "select seconds from app_usage_runs \
                 where tenant_id = $1 and instance_id = $2 and run_started = $3",
            )
            .bind(tenant)
            .bind(r.instance.0)
            .bind(r.started)
            .fetch_optional(&mut *tx)
            .await?;
            r.count_after(counted.unwrap_or(0), &mut added);
            sqlx::query(
                "insert into app_usage_runs as u \
                   (tenant_id, instance_id, run_started, seconds, last_at) \
                 values ($1, $2, $3, $4, $5) on conflict (tenant_id, instance_id, run_started) \
                 do update set seconds = greatest(u.seconds, excluded.seconds), \
                   last_at = greatest(u.last_at, excluded.last_at)",
            )
            .bind(tenant)
            .bind(r.instance.0)
            .bind(r.started)
            .bind(r.so_far.seconds)
            .bind(r.so_far.until)
            .execute(&mut *tx)
            .await?;
        }
        add_counters(&mut tx, tenant, &added).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn claim_storage_day(
        &self,
        tenant: TenantId,
        day: Date,
        now: OffsetDateTime,
    ) -> Result<StorageClaim> {
        let claim = Uuid::now_v7();
        let mut tx = self.tenant_tx(tenant).await?;
        let n = sqlx::query(
            "insert into app_storage_days as d (tenant_id, day, claim, claimed_at) \
             values ($1, $2, $3, $4) on conflict (tenant_id, day) \
             do update set claim = excluded.claim, claimed_at = excluded.claimed_at \
               where d.measured_at is null and d.claimed_at <= $5",
        )
        .bind(tenant)
        .bind(day)
        .bind(claim)
        .bind(now)
        .bind(now - SNAPSHOT_LEASE)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let done: bool = sqlx::query_scalar(
            "select measured_at is not null from app_storage_days \
             where tenant_id = $1 and day = $2",
        )
        .bind(tenant)
        .bind(day)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(match (n, done) {
            (1, _) => StorageClaim::Mine(claim),
            (_, true) => StorageClaim::Done,
            _ => StorageClaim::Held,
        })
    }

    async fn put_storage_day(
        &self,
        tenant: TenantId,
        day: Date,
        claim: Uuid,
        bytes: i64,
    ) -> Result<bool> {
        let mut tx = self.tenant_tx(tenant).await?;
        let n = sqlx::query(
            "update app_storage_days set measured_at = now(), bytes = $4 \
             where tenant_id = $1 and day = $2 and claim = $3 and measured_at is null",
        )
        .bind(tenant)
        .bind(day)
        .bind(claim)
        .bind(bytes.max(0))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(n == 1)
    }

    async fn storage_bytes(&self, tenant: TenantId) -> Result<Option<i64>> {
        let mut tx = self.tenant_tx(tenant).await?;
        let b = sqlx::query_scalar(
            "select bytes from app_storage_days where tenant_id = $1 and measured_at is not null \
             order by day desc limit 1",
        )
        .bind(tenant)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(b)
    }

    async fn lock_space(&self, tenant: TenantId) -> Result<SpaceLock> {
        // Dropping the transaction ends it, and the lock with it.
        Ok(Box::new(self.locked_tx(tenant, SPACE_LOCK).await?))
    }

    async fn suspensions(&self) -> Result<Vec<Suspension>> {
        let mut tx = self.system_tx().await?;
        let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "select tenant_id, app_node_id from app_usage_suspensions order by 1, 2",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows
            .into_iter()
            .map(|(t, a)| Suspension {
                tenant: TenantId(t),
                app: NodeId(a),
            })
            .collect())
    }

    async fn add_suspension(&self, s: Suspension) -> Result<()> {
        let mut tx = self.tenant_tx(s.tenant).await?;
        sqlx::query(
            "insert into app_usage_suspensions (tenant_id, app_node_id) values ($1, $2) \
             on conflict do nothing",
        )
        .bind(s.tenant)
        .bind(s.app.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn remove_suspension(&self, s: Suspension) -> Result<()> {
        let mut tx = self.tenant_tx(s.tenant).await?;
        sqlx::query("delete from app_usage_suspensions where tenant_id = $1 and app_node_id = $2")
            .bind(s.tenant)
            .bind(s.app.0)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn prune(&self, now: OffsetDateTime) -> Result<u64> {
        let mut tx = self.system_tx().await?;
        let batches = sqlx::query("delete from app_usage_batches where applied_at < $1")
            .bind(now - BATCH_MEMORY)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        let slots = sqlx::query("delete from app_usage_slots where slot_at < $1")
            .bind(now - SLOT_MEMORY)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        let runs = sqlx::query("delete from app_usage_runs where last_at < $1")
            .bind(now - RUN_MEMORY)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(batches + slots + runs)
    }
}
