//! The end of old records (card ERASE-1, decision 0011-1).
//!
//! | Records | Kept | Then |
//! |---|---|---|
//! | `audit` (what people did) | [`AUDIT_DAYS`] days | deleted |
//! | the network address and the browser in `audit` | [`AUDIT_CLIENT_DAYS`] days | cleared, the row stays |
//! | `journal` (changes) | [`JOURNAL_DAYS`] days | deleted; [`crate::journal::anchors`] keeps the IDs that the changes feed needs |
//! | `journal_addresses` (addresses of email grantees) | [`JOURNAL_DAYS`] days after the last entry that names the grant | deleted |
//! | the payload of finished `provider_deliveries` (the person and the item of a change) | [`JOURNAL_DAYS`] days | cleared, the row stays: `is_copy_target` reads it; an unfinished delivery stays whole |
//! | `database_queries` (the query log) | [`QUERY_DAYS`] days | deleted |
//!
//! The times are the same for every space. `ruum-server` runs [`run`] when it has a database. One
//! pass goes through the spaces. In each it works in transactions of at most [`BATCH`] rows, and
//! at most [`MAX_BATCHES`] of them per kind of record, so a space with a long history does not hold
//! up the others; the next pass goes on. An error in one space is logged and the pass goes on.
//!
//! **Dry run.** Deleting cannot be undone, so [`Mode::DryRun`] is what a server does without a
//! setting (`RUUM_RETENTION`): it counts what a pass would delete, writes the counts to the log and
//! changes nothing. `on` deletes.
//!
//! `listAuditLog` shows the audit rows and the journal together, so after 90 days it shows
//! sign-ins, members, agents and keys, and no longer each change of a file.

use crate::error::{Error, Result};
use crate::ids::TenantId;
use crate::journal::postgres::{begin_tenant, drop_purged_batch, expire_batch};
use sqlx::{PgConnection, PgPool};
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

/// How long the audit log is kept.
pub const AUDIT_DAYS: i64 = 365;
/// How long an audit row keeps the network address and the browser.
pub const AUDIT_CLIENT_DAYS: i64 = 90;
/// How long the journal is kept.
pub const JOURNAL_DAYS: i64 = 90;
/// How long the query log of databases is kept.
pub const QUERY_DAYS: i64 = 90;

/// For how long the journal can prove that nobody else touched a node: a node made after this
/// time ago has all its entries still. One day less than [`JOURNAL_DAYS`], for the clocks of the
/// servers and for a pass that runs meanwhile. A service that removes a node on that proof asks
/// this first (`nodes::rules::check_discard`, the unfinished reports of `issues`).
pub const JOURNAL_PROOF: time::Duration = time::Duration::days(JOURNAL_DAYS - 1);

/// The most rows of one transaction (provisional).
pub const BATCH: i64 = 1000;
/// The most transactions per space and kind of record in one pass (provisional): 100,000 rows.
pub const MAX_BATCHES: u32 = 100;
/// A dry run stops counting here, per space and kind of record.
pub const COUNT_CAP: i64 = 1_000_000;
/// How often a pass starts.
pub const PASS_EVERY: Duration = Duration::from_secs(3600);

/// Whether a pass deletes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Counts only.
    DryRun,
    On,
}

impl Mode {
    /// Reads `RUUM_RETENTION`: `on` deletes; unset, empty or `dry-run` counts only. Any other
    /// value is an error, so a typing mistake never decides about data.
    pub fn from_setting(value: Option<&str>) -> Result<Self> {
        match value.map(str::trim) {
            None | Some("" | "dry-run") => Ok(Self::DryRun),
            Some("on") => Ok(Self::On),
            Some(_) => Err(Error::Internal(
                "RUUM_RETENTION must be `on` or `dry-run`".into(),
            )),
        }
    }
}

/// How many rows a pass deleted (or cleared), or would delete.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub audit: u64,
    pub audit_clients: u64,
    pub journal: u64,
    /// Nodes below purged folders whose kept facts (`journal_anchors`) went. A dry run counts 0:
    /// it deletes no entry of a purge, so there is nothing to clean up after.
    pub anchors: u64,
    pub addresses: u64,
    pub deliveries: u64,
    pub queries: u64,
    /// Spaces with at least one such row.
    pub tenants: u64,
    /// Spaces with more rows than one pass handles (or than a dry run counts).
    pub unfinished: u64,
    /// Spaces that failed (each with a line in the log).
    pub failed: u64,
}

/// The kinds of records, each with its own time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Audit,
    AuditClient,
    Journal,
    /// After [`Kind::Journal`]: the facts of the nodes below purged folders.
    Anchor,
    Address,
    /// The payload of a finished hook delivery.
    Delivery,
    Query,
}

const KINDS: [Kind; 7] = [
    Kind::Audit,
    Kind::AuditClient,
    Kind::Journal,
    Kind::Anchor,
    Kind::Address,
    Kind::Delivery,
    Kind::Query,
];

impl Kind {
    fn cutoff(self, now: OffsetDateTime) -> OffsetDateTime {
        let days = match self {
            Kind::Audit => AUDIT_DAYS,
            Kind::AuditClient => AUDIT_CLIENT_DAYS,
            Kind::Journal | Kind::Anchor | Kind::Address | Kind::Delivery => JOURNAL_DAYS,
            Kind::Query => QUERY_DAYS,
        };
        now - time::Duration::days(days)
    }

    /// One batch in the caller's transaction; returns the rows it changed, and whether there may
    /// be more.
    async fn delete(
        self,
        conn: &mut PgConnection,
        tenant: TenantId,
        cutoff: OffsetDateTime,
        limit: i64,
    ) -> Result<(u64, bool)> {
        let full = |n: u64| (n, n >= limit.unsigned_abs());
        let sql = match self {
            Kind::Journal => {
                return Ok(full(expire_batch(conn, tenant, cutoff, limit).await?));
            }
            Kind::Anchor => return drop_purged_batch(conn, tenant, limit).await,
            Kind::Audit => {
                "delete from audit where tenant_id = $1 and id in (select id from audit \
                 where tenant_id = $1 and at < $2 order by at limit $3)"
            }
            Kind::AuditClient => {
                "update audit set ip = null, user_agent = null where tenant_id = $1 and id in \
                 (select id from audit where tenant_id = $1 and at < $2 \
                  and (ip is not null or user_agent is not null) order by at limit $3)"
            }
            // A new entry can name an old grant right now and make its address young again. The
            // lock waits for that write, and then reads the time again. `materialized`: a locking
            // subquery that runs twice would lock, and delete, more than `limit` rows.
            Kind::Address => {
                "with old as materialized (select grant_id from journal_addresses \
                 where tenant_id = $1 and last_named_at < $2 \
                 order by last_named_at limit $3 for update) \
                 delete from journal_addresses a using old \
                 where a.tenant_id = $1 and a.grant_id = old.grant_id"
            }
            Kind::Delivery => {
                "update provider_deliveries set payload = '{}', last_error = null \
                 where tenant_id = $1 and delivery_id in \
                 (select delivery_id from provider_deliveries where tenant_id = $1 \
                  and created_at < $2 and delivered_at is not null and payload <> '{}'::jsonb \
                  order by created_at limit $3)"
            }
            Kind::Query => {
                "delete from database_queries where tenant_id = $1 and id in \
                 (select id from database_queries where tenant_id = $1 and at < $2 \
                  order by at limit $3)"
            }
        };
        let n = sqlx::query(sql)
            .bind(tenant.0)
            .bind(cutoff)
            .bind(limit)
            .execute(conn)
            .await?
            .rows_affected();
        Ok(full(n))
    }

    /// How many rows [`Kind::delete`] would change in the end, at most `cap`.
    async fn count(
        self,
        conn: &mut PgConnection,
        tenant: TenantId,
        cutoff: OffsetDateTime,
        cap: i64,
    ) -> Result<u64> {
        let sql = match self {
            // The unbroken run of old entries (`expire_batch`).
            Kind::Journal => {
                "with oldest as (select seq, at from journal where tenant_id = $1 \
                                 order by seq limit $3), \
                 kept as (select min(seq) as seq from oldest where at >= $2) \
                 select count(*) from oldest, kept where kept.seq is null or oldest.seq < kept.seq"
            }
            Kind::Anchor => return Ok(0),
            Kind::Audit => {
                "select count(*) from (select 1 from audit where tenant_id = $1 and at < $2 \
                 limit $3) x"
            }
            Kind::AuditClient => {
                "select count(*) from (select 1 from audit where tenant_id = $1 and at < $2 \
                 and (ip is not null or user_agent is not null) limit $3) x"
            }
            Kind::Address => {
                "select count(*) from (select 1 from journal_addresses where tenant_id = $1 \
                 and last_named_at < $2 limit $3) x"
            }
            Kind::Delivery => {
                "select count(*) from (select 1 from provider_deliveries where tenant_id = $1 \
                 and created_at < $2 and delivered_at is not null and payload <> '{}'::jsonb \
                 limit $3) x"
            }
            Kind::Query => {
                "select count(*) from (select 1 from database_queries where tenant_id = $1 \
                 and at < $2 limit $3) x"
            }
        };
        let n: i64 = sqlx::query_scalar(sql)
            .bind(tenant.0)
            .bind(cutoff)
            .bind(cap)
            .fetch_one(conn)
            .await?;
        Ok(n.unsigned_abs())
    }
}

impl Counts {
    fn of(&mut self, kind: Kind) -> &mut u64 {
        match kind {
            Kind::Audit => &mut self.audit,
            Kind::AuditClient => &mut self.audit_clients,
            Kind::Journal => &mut self.journal,
            Kind::Anchor => &mut self.anchors,
            Kind::Address => &mut self.addresses,
            Kind::Delivery => &mut self.deliveries,
            Kind::Query => &mut self.queries,
        }
    }
}

/// The work of one pass; the tests make it small.
#[derive(Clone, Copy, Debug)]
struct Limits {
    batch: i64,
    batches: u32,
    count_cap: i64,
}

const LIMITS: Limits = Limits {
    batch: BATCH,
    batches: MAX_BATCHES,
    count_cap: COUNT_CAP,
};

/// One pass over every space.
pub async fn pass(pool: &PgPool, mode: Mode, now: OffsetDateTime) -> Result<Counts> {
    crate::db_pool::with_maintenance_timeouts(pass_here(pool, mode, now, LIMITS)).await
}

async fn pass_here(
    pool: &PgPool,
    mode: Mode,
    now: OffsetDateTime,
    limits: Limits,
) -> Result<Counts> {
    let mut total = Counts::default();
    let mut after = Uuid::nil();
    loop {
        // The list of spaces is a system read, as in the other sweeps; the work in a space runs
        // with the row-level security of that space.
        let mut tx = pool.begin().await?;
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await?;
        let tenants: Vec<Uuid> =
            sqlx::query_scalar("select id from tenants where id > $1 order by id limit 500")
                .bind(after)
                .fetch_all(&mut *tx)
                .await?;
        tx.commit().await?;
        let Some(last) = tenants.last() else {
            return Ok(total);
        };
        after = *last;
        for t in tenants {
            let tenant = TenantId(t);
            let before = total;
            let mut unfinished = false;
            let mut failed = false;
            // Each kind on its own: a failure in one does not stop the others.
            for kind in KINDS {
                match one(pool, tenant, kind, mode, kind.cutoff(now), limits).await {
                    Ok((n, more)) => {
                        *total.of(kind) += n;
                        unfinished |= more;
                    }
                    Err(e) => {
                        failed = true;
                        tracing::warn!(%tenant, ?kind, error = %e, "the retention failed in a space");
                    }
                }
            }
            total.tenants += u64::from(total != before);
            total.unfinished += u64::from(unfinished);
            total.failed += u64::from(failed);
        }
    }
}

/// One kind of record in one space: the rows, and whether some are left.
async fn one(
    pool: &PgPool,
    tenant: TenantId,
    kind: Kind,
    mode: Mode,
    cutoff: OffsetDateTime,
    limits: Limits,
) -> Result<(u64, bool)> {
    if mode == Mode::DryRun {
        let mut tx = begin_tenant(pool, tenant).await?;
        let n = kind
            .count(&mut tx, tenant, cutoff, limits.count_cap)
            .await?;
        tx.commit().await?;
        return Ok((n, n >= limits.count_cap.unsigned_abs()));
    }
    let mut done = 0;
    for _ in 0..limits.batches {
        let mut tx = begin_tenant(pool, tenant).await?;
        // One server at a time in a space: the anchors of the journal follow the order of its
        // entries. Another server that is at work here does the rest.
        let mine: bool =
            sqlx::query_scalar("select pg_try_advisory_xact_lock(hashtextextended($1, 0))")
                .bind(format!("ruum.retention:{tenant}"))
                .fetch_one(&mut *tx)
                .await?;
        if !mine {
            return Ok((done, false));
        }
        let (n, more) = kind.delete(&mut tx, tenant, cutoff, limits.batch).await?;
        tx.commit().await?;
        done += n;
        if !more {
            return Ok((done, false));
        }
    }
    Ok((done, true))
}

/// A pass every [`PASS_EVERY`], for ever. The counts go to the log after each pass, also when
/// they are zero, so an operator can read them before turning the deletion on.
pub async fn run(pool: PgPool, mode: Mode) {
    let mut tick = tokio::time::interval(PASS_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        match pass(&pool, mode, crate::now()).await {
            Ok(c) => {
                let what = match mode {
                    Mode::DryRun => "retention dry run: nothing deleted, these rows are too old",
                    Mode::On => "retention: old rows deleted",
                };
                tracing::info!(
                    audit = c.audit,
                    audit_clients = c.audit_clients,
                    journal = c.journal,
                    anchors = c.anchors,
                    addresses = c.addresses,
                    deliveries = c.deliveries,
                    queries = c.queries,
                    tenants = c.tenants,
                    unfinished = c.unfinished,
                    failed = c.failed,
                    "{what}"
                );
            }
            Err(e) => tracing::warn!(error = %e, "the retention pass failed"),
        }
    }
}

#[cfg(test)]
mod tests;
