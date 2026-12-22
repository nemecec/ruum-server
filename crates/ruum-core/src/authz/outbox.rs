//! The outbox of relationship writes (table `authz_outbox`, migration 0001).
//!
//! Postgres is the source of truth, SpiceDB holds the same facts as relationships. A write that
//! changes relationships must never leave the two apart, so it goes in this order:
//!
//! 1. In the Postgres transaction of the change, [`enqueue`] stores the relationship updates.
//! 2. After the commit, [`apply`] sends them to SpiceDB ([`super::Authz::write`]). Touch and
//!    delete are idempotent, so a retry is safe. It stores the returned ZedToken and sets
//!    `applied_at`. [`apply_after_commit`] does this on a new connection and leaves a failure to
//!    the worker.
//! 3. A background worker ([`run_worker`], [`apply_pending`]) applies rows that step 2 did not
//!    finish (crash, SpiceDB down), oldest first per tenant.
//!
//! [`apply`] applies the pending rows of the tenant in `id` order up to the given row, under a
//! row lock, so two requests of one tenant never apply their updates out of order.
//!
//! Read-after-write: the request that wrote reads at least as fresh as the ZedToken of step 2
//! (the engine raises the request's floor); every other request, on any server, starts with
//! the floor [`latest_token`] of its tenant ([`PgFreshness`], decision 0002-4).
//!
//! Failures and the revocation window: a write commits and returns success even when step 2
//! fails (it retries a few times first, [`AFTER_COMMIT_RETRIES`]). Until the worker applies the
//! row, the engine still has the old relationships: a removed grant or a revoked share link
//! stays effective, and share-link access tokens issued before keep working (they live at most
//! [`crate::sharing::rules::LINK_ACCESS_TOKEN_SECONDS`]). Each failure is recorded on the row
//! that failed (`attempts`, `last_error`); from [`STUCK_ATTEMPTS`] attempts on, every failure is
//! logged at error level. [`pending_stats`] gives the count and the age of the oldest pending
//! row; the worker logs an error while that age is above [`PENDING_ALERT_SECONDS`].
//!
//! # A row that the engine refuses (card TREE-1, AUTHZ-1)
//!
//! While the engine is away, the rows of a tenant wait in their order. A row that the engine
//! *refuses* ([`Error::EngineRefused`]: the same write fails for ever) must not hold back the
//! later rows of its tenant, above all not the revocations. So it is set aside:
//!
//! - Everything in it that the engine takes is applied, in the order of [`super::batch`]. The
//!   row stays pending with only the updates that are left, and `retry_at` (migration 0051) says
//!   when to try them again ([`backoff_seconds`]). The refusal is logged at error level.
//! - The later rows go on. When one of them names a relationship that a row set aside still
//!   names, that update goes from the row set aside: it is older, and a late try must not bring
//!   back what a later row took away. When the later row must wait too, a right that it names is
//!   still its business alone: the touch goes from the older row, so the older row, which can be
//!   due first, never gives it.
//! - One case stays closed: when the refused update takes rights away by a touch
//!   ([`super::batch::NARROWING`], for example `content_viewer`), a later touch could give more
//!   than anybody meant. Then the later rows apply only what takes rights away; the rest waits
//!   with a `retry_at` of its own. When the hold ends, all rows that wait are due at once
//!   ([`apply_rows`]), so they go in their order: a grant never waits less than the later change
//!   that takes it away again.
//!
//! The previous release does not know `retry_at`. It tries a row that is set aside again and
//! holds the later rows back, as it always did; it never applies them out of order.
//!
//! # Tenants do not wait for each other (RELIABILITY-4)
//!
//! [`apply_pending`] takes the oldest due rows of every tenant, not the oldest rows of all.
//!
//! Row-level security: [`enqueue`] runs in the caller's transaction, which has set
//! `ruum.tenant_id`. The functions that take a pool set `ruum.system = 'on'` (worker) or
//! `ruum.tenant_id` (one tenant) on their own transactions.

use super::batch::{Stage, Unit, units};
use super::{Authz, ConsistencyToken, Relationship, RelationshipUpdate};
use crate::error::{Error, Result};
use crate::ids::TenantId;
use sqlx::{PgConnection, PgPool, Row};
use std::collections::HashSet;
use std::time::Duration;

/// How many times [`apply_after_commit`] tries again (after 50 ms, then 200 ms) before it leaves
/// the rows to the worker.
pub const AFTER_COMMIT_RETRIES: usize = 2;

/// From this many failed attempts on one row, the failures are logged at error level (an alert):
/// the row holds back the later rows of its tenant.
pub const STUCK_ATTEMPTS: i32 = 10;

/// The most due rows of one tenant that one round of the worker applies.
const ROWS_PER_TENANT: i64 = 500;

/// The most single updates of one row that are tried and refused in one go. More refusals mean
/// that the engine refuses everything (no schema), so the rest waits for the next try.
/// Provisional: not measured.
const MAX_REFUSALS: usize = 20;

/// The first and the longest wait before a refused row is tried again. Provisional: a refusal
/// ends only with a repair or a release, so a try every ten minutes is enough and costs little.
const FIRST_RETRY_SECONDS: i64 = 30;
const LONGEST_RETRY_SECONDS: i64 = 600;

/// The worker logs an error while the oldest pending row is older than this. Provisional.
pub const PENDING_ALERT_SECONDS: f64 = 300.0;

/// How often the worker reads [`pending_stats`].
const STATS_EVERY: Duration = Duration::from_secs(60);

/// How long a refused row waits after its try number `attempts` (from 1): twice as long each
/// time.
fn backoff_seconds(attempts: i32) -> i64 {
    let doublings = attempts.saturating_sub(1).clamp(0, 10) as u32;
    (FIRST_RETRY_SECONDS << doublings).min(LONGEST_RETRY_SECONDS)
}

/// Stores relationship updates in the caller's transaction. Returns the outbox row ID.
pub async fn enqueue(
    conn: &mut PgConnection,
    tenant: TenantId,
    updates: &[RelationshipUpdate],
) -> Result<i64> {
    let json = serde_json::to_value(updates).map_err(|e| Error::Internal(e.to_string()))?;
    let id: i64 = sqlx::query_scalar(
        "insert into authz_outbox (tenant_id, updates) values ($1, $2) returning id",
    )
    .bind(tenant.0)
    .bind(json)
    .fetch_one(conn)
    .await?;
    Ok(id)
}

/// Applies one outbox row to the engine and marks it applied. Returns the ZedToken. Pending rows
/// of the same tenant with a smaller `id` are applied first. A row that is already applied
/// returns its stored token.
///
/// Call it inside a transaction (it locks the rows until the commit). On an engine error the
/// row stays pending and the error is returned; record it with [`record_failure`] on another
/// transaction, because the caller's transaction will roll back.
pub async fn apply(
    conn: &mut PgConnection,
    authz: &dyn Authz,
    tenant: TenantId,
    id: i64,
) -> Result<ConsistencyToken> {
    let done = apply_rows(conn, authz, tenant, id)
        .await
        .map_err(|f| f.error)?;
    done.token
        .ok_or_else(|| Error::EngineRefused(format!("authz outbox row {id} waits")))
}

/// A failed [`apply_rows`]: the row at which the engine failed (if it did) and the error.
struct ApplyFailure {
    row: Option<i64>,
    error: Error,
}

impl From<Error> for ApplyFailure {
    fn from(error: Error) -> Self {
        Self { row: None, error }
    }
}

impl From<sqlx::Error> for ApplyFailure {
    fn from(e: sqlx::Error) -> Self {
        Error::from(e).into()
    }
}

/// The end of [`apply_rows`].
struct Applied {
    /// The token of the asked row; `None` when that row waits (refused, or behind a refusal).
    token: Option<ConsistencyToken>,
    /// How many rows are applied now that were pending before.
    rows: usize,
    /// The rows that the engine refused in this call: row, attempts, updates left, message.
    refused: Vec<(i64, i32, usize, String)>,
}

/// A pending row that is not applied in this pass: set aside, or behind such a row.
struct Waiting {
    row: i64,
    /// The updates that are still to do.
    left: Vec<RelationshipUpdate>,
    /// `left` differs from the stored updates.
    changed: bool,
    /// The row was tried in this pass: the attempts so far and the reason that it waits.
    tried: Option<(i32, String)>,
}

/// Whether later touches must wait for a row with these updates left: something that takes
/// rights away is not in the engine yet.
fn holds_grants_back(left: &[RelationshipUpdate]) -> bool {
    left.iter().any(|u| Stage::of(u) == Stage::TouchNarrowing)
}

/// What [`send`] did with the updates of one row.
#[derive(Default)]
struct Sent {
    token: Option<ConsistencyToken>,
    applied: Vec<RelationshipUpdate>,
    left: Vec<RelationshipUpdate>,
    refusal: Option<String>,
}

fn flat(units: &[Unit]) -> Vec<RelationshipUpdate> {
    units.iter().flat_map(|u| u.updates.clone()).collect()
}

/// Sends the updates of one row. When the engine refuses them, sends everything that it takes,
/// by halves, in the order of [`super::batch`]. With `held`, or from the moment that a touch
/// that takes rights away is refused, sends only what takes rights away. An error means that the
/// engine is away: nothing is known about the row, and the whole row is tried again.
async fn send(authz: &dyn Authz, updates: Vec<RelationshipUpdate>, mut held: bool) -> Result<Sent> {
    if !held || updates.is_empty() {
        match authz.write(updates.clone()).await {
            Ok(t) => {
                return Ok(Sent {
                    token: Some(t),
                    applied: updates,
                    ..Sent::default()
                });
            }
            Err(Error::EngineRefused(_)) => {}
            Err(e) => return Err(e),
        }
    }
    let all = units(updates);
    let mut sent = Sent::default();
    let mut refusals = 0;
    // A stack: the first half of a refused part goes before the second one.
    let mut todo: Vec<&[Unit]> = vec![all.as_slice()];
    while let Some(mut part) = todo.pop() {
        if held {
            let (narrowing, rest) = part.split_at(part.partition_point(|u| u.stage.narrows()));
            sent.left.extend(flat(rest));
            part = narrowing;
        }
        if part.is_empty() {
            continue;
        }
        if refusals >= MAX_REFUSALS {
            held |= part.iter().any(|u| u.stage == Stage::TouchNarrowing);
            sent.left.extend(flat(part));
            continue;
        }
        match authz.write(flat(part)).await {
            Ok(t) => {
                sent.token = Some(t);
                sent.applied.extend(flat(part));
            }
            Err(Error::EngineRefused(m)) => {
                sent.refusal = Some(m);
                if let [one] = part {
                    refusals += 1;
                    held |= one.stage == Stage::TouchNarrowing;
                    sent.left.extend(one.updates.clone());
                } else {
                    let (first, second) = part.split_at(part.len() / 2);
                    todo.push(second);
                    todo.push(first);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(sent)
}

/// Applies the pending rows of the tenant up to `id`, in order (see the module docs for a row
/// that the engine refuses).
async fn apply_rows(
    conn: &mut PgConnection,
    authz: &dyn Authz,
    tenant: TenantId,
    id: i64,
) -> std::result::Result<Applied, ApplyFailure> {
    let rows = sqlx::query(
        "select id, updates, applied_at is not null as applied, zed_token, attempts, \
         coalesce(retry_at > now(), false) as parked, retry_at is not null as set_aside \
         from authz_outbox \
         where tenant_id = $1 and id <= $2 and (applied_at is null or id = $2) \
         order by id for update",
    )
    .bind(tenant.0)
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    if rows.last().map(|r| r.get::<i64, _>("id")) != Some(id) {
        return Err(Error::not_found("authz outbox row").into());
    }
    let mut out = Applied {
        token: None,
        rows: 0,
        refused: Vec::new(),
    };
    let mut waiting: Vec<Waiting> = Vec::new();
    // The newest token of this pass, for a row that a later row makes empty.
    let mut newest: Option<ConsistencyToken> = None;
    // Whether a row held the later grants back, before this pass or in it.
    let mut held_back = false;
    for row in rows {
        let row_id: i64 = row.get("id");
        if row.get::<bool, _>("applied") {
            out.token = row
                .get::<Option<String>, _>("zed_token")
                .map(ConsistencyToken);
            continue;
        }
        let updates: Vec<RelationshipUpdate> = serde_json::from_value(row.get("updates"))
            .map_err(|e| Error::Internal(format!("authz outbox row {row_id}: bad updates: {e}")))?;
        if row.get::<bool, _>("set_aside") {
            held_back |= holds_grants_back(&updates);
        }
        if row.get::<bool, _>("parked") {
            waiting.push(Waiting {
                row: row_id,
                left: updates,
                changed: false,
                tried: None,
            });
            continue;
        }
        let held = waiting.iter().any(|w| holds_grants_back(&w.left));
        let sent = send(authz, updates, held)
            .await
            .map_err(|error| ApplyFailure {
                row: Some(row_id),
                error,
            })?;
        // What this row did, and what it still has to do, is newer than what the rows set aside
        // still want.
        drop_superseded(&mut waiting, &sent.applied);
        drop_older_grants(&mut waiting, &sent.left);
        newest = sent.token.or(newest);
        if sent.left.is_empty() {
            mark_applied(&mut *conn, tenant, row_id, newest.as_ref()).await?;
            out.rows += 1;
            if row_id == id {
                out.token = newest.clone();
            }
            continue;
        }
        let attempts = row.get::<i32, _>("attempts") + 1;
        let why = match sent.refusal {
            Some(m) => {
                out.refused
                    .push((row_id, attempts, sent.left.len(), m.clone()));
                m
            }
            None => "waits for an earlier row that the engine refused".to_string(),
        };
        held_back |= holds_grants_back(&sent.left);
        waiting.push(Waiting {
            row: row_id,
            left: sent.left,
            changed: true,
            tried: Some((attempts, why)),
        });
    }
    let released = held_back && !waiting.iter().any(|w| holds_grants_back(&w.left));
    for w in waiting {
        if w.left.is_empty() {
            mark_applied(&mut *conn, tenant, w.row, newest.as_ref()).await?;
            out.rows += 1;
            continue;
        }
        if !w.changed {
            continue;
        }
        let left = serde_json::to_value(&w.left).map_err(|e| Error::Internal(e.to_string()))?;
        sqlx::query("update authz_outbox set updates = $3 where tenant_id = $1 and id = $2")
            .bind(tenant.0)
            .bind(w.row)
            .bind(left)
            .execute(&mut *conn)
            .await?;
        if let Some((attempts, why)) = w.tried {
            sqlx::query(
                "update authz_outbox set attempts = $3, last_error = $4, \
                 retry_at = now() + make_interval(secs => $5) where tenant_id = $1 and id = $2",
            )
            .bind(tenant.0)
            .bind(w.row)
            .bind(attempts)
            .bind(why)
            .bind(backoff_seconds(attempts) as f64)
            .execute(&mut *conn)
            .await?;
        }
    }
    if released {
        // The rows that waited behind the hold have times of their own. By those times an older
        // grant could be due minutes before the later row that takes it away.
        sqlx::query(
            "update authz_outbox set retry_at = null \
             where tenant_id = $1 and applied_at is null and retry_at is not null",
        )
        .bind(tenant.0)
        .execute(&mut *conn)
        .await?;
    }
    Ok(out)
}

/// Takes the relationships that a later row has written out of the rows that wait.
fn drop_superseded(waiting: &mut [Waiting], applied: &[RelationshipUpdate]) {
    if waiting.is_empty() || applied.is_empty() {
        return;
    }
    let named: HashSet<&Relationship> = applied.iter().map(|u| u.relationship()).collect();
    for w in waiting {
        let before = w.left.len();
        w.left.retain(|u| !named.contains(u.relationship()));
        w.changed |= w.left.len() != before;
    }
}

/// Takes the touches that give a right out of the rows that wait, when a later row that must wait
/// as well names the relationship: the older row can be due first, and would bring back what the
/// later row takes away or limits. Only these: a touch that takes rights away must stay in the
/// older row, because it holds the grants of that row back.
fn drop_older_grants(waiting: &mut [Waiting], left: &[RelationshipUpdate]) {
    if waiting.is_empty() || left.is_empty() {
        return;
    }
    let named: HashSet<&Relationship> = left.iter().map(|u| u.relationship()).collect();
    for w in waiting {
        let before = w.left.len();
        w.left
            .retain(|u| Stage::of(u) != Stage::TouchGranting || !named.contains(u.relationship()));
        w.changed |= w.left.len() != before;
    }
}

async fn mark_applied(
    conn: &mut PgConnection,
    tenant: TenantId,
    id: i64,
    token: Option<&ConsistencyToken>,
) -> Result<()> {
    sqlx::query(
        "update authz_outbox set applied_at = now(), zed_token = $3, attempts = attempts + 1, \
         last_error = null, retry_at = null where tenant_id = $1 and id = $2",
    )
    .bind(tenant.0)
    .bind(id)
    .bind(token.map(|t| t.0.as_str()))
    .execute(conn)
    .await?;
    Ok(())
}

/// Logs the rows that the engine refused. Always an error: a refusal is a defect of the row or of
/// the schema, never a passing state.
fn log_refused(tenant: TenantId, done: &Applied) {
    for (row, attempts, left, message) in &done.refused {
        tracing::error!(
            %tenant, outbox_id = row, attempts, updates_left = left, error = %message,
            "the engine refused an authz outbox row; it is set aside and tried again later"
        );
    }
}

/// Records a failed attempt on a pending row. Returns the attempts of the row so far (`None`
/// when the row is not pending).
pub async fn record_failure(
    conn: &mut PgConnection,
    tenant: TenantId,
    id: i64,
    error: &str,
) -> Result<Option<i32>> {
    Ok(sqlx::query_scalar(
        "update authz_outbox set attempts = attempts + 1, last_error = $3 \
         where tenant_id = $1 and id = $2 and applied_at is null returning attempts",
    )
    .bind(tenant.0)
    .bind(id)
    .bind(error)
    .fetch_optional(conn)
    .await?)
}

/// Records a failure of [`apply_rows`] on its own transaction: on the row that the engine
/// refused, or on `fallback` when the failure was not the engine's. Logs it, at error level from
/// [`STUCK_ATTEMPTS`] on.
async fn note_failure(pool: &PgPool, tenant: TenantId, fallback: i64, f: &ApplyFailure) {
    let row = f.row.unwrap_or(fallback);
    let msg = f.error.to_string();
    let attempts = async {
        let mut tx = pool.begin().await?;
        set_tenant(&mut tx, tenant).await?;
        let n = record_failure(&mut tx, tenant, row, &msg).await?;
        tx.commit().await?;
        Ok::<_, Error>(n)
    }
    .await;
    match attempts {
        Ok(Some(n)) if n >= STUCK_ATTEMPTS => tracing::error!(
            %tenant, outbox_id = row, attempts = n, error = %msg,
            "authz outbox row is stuck; it holds back the later rows of its tenant"
        ),
        Ok(n) => tracing::warn!(
            %tenant, outbox_id = row, attempts = ?n, error = %msg,
            "authz outbox apply failed; the worker retries"
        ),
        Err(e) => tracing::warn!(
            %tenant, outbox_id = row, error = %msg, record_error = %e,
            "authz outbox apply failed and the failure could not be recorded"
        ),
    }
}

/// Applies outbox rows right after the commit of the write that enqueued them, on new
/// transactions of `pool`. Tries again [`AFTER_COMMIT_RETRIES`] times, so a short engine hiccup
/// does not leave a revocation to the worker. Returns the ZedToken of the last row, or `None`
/// when the engine failed or refused the last row: the row stays pending for the worker, and the
/// failure is logged and recorded on the row that failed.
pub async fn apply_after_commit(
    pool: &PgPool,
    authz: &dyn Authz,
    tenant: TenantId,
    ids: &[i64],
) -> Option<ConsistencyToken> {
    let last = *ids.iter().max()?;
    let mut failure = None;
    for attempt in 0..=AFTER_COMMIT_RETRIES {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(if attempt == 1 { 50 } else { 200 })).await;
        }
        let res = async {
            let mut tx = pool.begin().await?;
            set_tenant(&mut tx, tenant).await?;
            let done = apply_rows(&mut tx, authz, tenant, last).await?;
            tx.commit().await?;
            Ok::<_, ApplyFailure>(done)
        }
        .await;
        match res {
            Ok(done) => {
                log_refused(tenant, &done);
                return done.token;
            }
            Err(f) => failure = Some(f),
        }
    }
    if let Some(f) = failure {
        note_failure(pool, tenant, last, &f).await;
    }
    None
}

async fn set_tenant(conn: &mut PgConnection, tenant: TenantId) -> Result<()> {
    sqlx::query("select set_config('ruum.tenant_id', $1, true)")
        .bind(tenant.0.to_string())
        .execute(conn)
        .await?;
    Ok(())
}

/// The newest applied ZedToken of the tenant, for read-after-write consistency. `conn` must be
/// in a transaction that has set `ruum.tenant_id` to `tenant` (or `ruum.system`): under
/// row-level security it sees no row otherwise and answers `None`. Use [`PgFreshness`]. A row
/// without a token (a later row that waits took all its updates over) does not count: it wrote
/// nothing, and it must not hide the token of an older row.
pub async fn latest_token(
    conn: &mut PgConnection,
    tenant: TenantId,
) -> Result<Option<ConsistencyToken>> {
    let t: Option<String> = sqlx::query_scalar(
        "select zed_token from authz_outbox where tenant_id = $1 and applied_at is not null \
         and zed_token is not null order by id desc limit 1",
    )
    .bind(tenant.0)
    .fetch_optional(conn)
    .await?
    .flatten();
    Ok(t.map(ConsistencyToken))
}

/// The [`super::Freshness`] of the Postgres stores: the newest applied ZedToken of the tenant
/// from `authz_outbox`, read in a transaction that sets `ruum.tenant_id` (row-level security),
/// with the index `authz_outbox_token_idx`. An error fails the request.
#[derive(Clone, Debug)]
pub struct PgFreshness {
    pool: PgPool,
}

impl PgFreshness {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait::async_trait]
impl super::Freshness for PgFreshness {
    async fn tenant_token(&self, tenant: TenantId) -> Result<Option<ConsistencyToken>> {
        let mut tx = self.pool.begin().await?;
        set_tenant(&mut tx, tenant).await?;
        let t = latest_token(&mut tx, tenant).await?;
        tx.commit().await?;
        Ok(t)
    }
}

/// The pending rows of all tenants, for health checks, metrics and alerts.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct PendingStats {
    /// Rows not applied yet.
    pub count: i64,
    /// The age of the oldest pending row in seconds (0 when nothing is pending). Alert when it
    /// stays above a few seconds: revocations are not effective in the engine yet.
    pub oldest_age_seconds: f64,
    /// The most failed attempts of one pending row (a row at [`STUCK_ATTEMPTS`] or more is stuck).
    pub max_attempts: i32,
    /// Rows that the engine refused, and rows that wait behind them.
    pub set_aside: i64,
}

/// The [`PendingStats`] of the outbox (system mode).
pub async fn pending_stats(pool: &PgPool) -> Result<PendingStats> {
    let mut tx = pool.begin().await?;
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await?;
    let (count, oldest_age_seconds, max_attempts, set_aside): (i64, f64, i32, i64) =
        sqlx::query_as(
            "select count(*), \
         coalesce(extract(epoch from now() - min(created_at)), 0)::float8, \
         coalesce(max(attempts), 0), count(retry_at) \
         from authz_outbox where applied_at is null",
        )
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(PendingStats {
        count,
        oldest_age_seconds,
        max_attempts,
        set_aside,
    })
}

/// The number of rows that are not applied yet (all tenants). For health checks and tests.
pub async fn pending_count(pool: &PgPool) -> Result<i64> {
    let mut tx = pool.begin().await?;
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await?;
    let n: i64 = sqlx::query_scalar("select count(*) from authz_outbox where applied_at is null")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(n)
}

/// Applies up to `limit` due rows of every tenant, oldest first, tenant by tenant. Returns how
/// many rows were applied. A tenant whose rows fail keeps them for the next round (its later rows
/// wait, to keep the order), and it never takes the turn of another tenant: the bound counts the
/// rows of one tenant, not of all (RELIABILITY-4). Rows with a `retry_at` in the future are not
/// due.
pub async fn apply_pending(pool: &PgPool, authz: &dyn Authz, limit: i64) -> Result<usize> {
    let mut tx = pool.begin().await?;
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await?;
    // The newest of the oldest `limit` due rows of each tenant.
    let heads: Vec<(uuid::Uuid, i64)> = sqlx::query_as(
        "select tenant_id, max(id) from \
         (select tenant_id, id, row_number() over (partition by tenant_id order by id) as n \
          from authz_outbox where applied_at is null \
          and (retry_at is null or retry_at <= now())) p \
         where n <= $1 group by tenant_id order by min(id)",
    )
    .bind(limit)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;

    let mut applied = 0usize;
    for (tenant, last) in heads {
        let tenant = TenantId(tenant);
        let res = async {
            let mut tx = pool.begin().await?;
            set_tenant(&mut tx, tenant).await?;
            let done = apply_rows(&mut tx, authz, tenant, last).await?;
            tx.commit().await?;
            Ok::<_, ApplyFailure>(done)
        }
        .await;
        match res {
            Ok(done) => {
                log_refused(tenant, &done);
                applied += done.rows;
            }
            Err(f) => note_failure(pool, tenant, last, &f).await,
        }
    }
    Ok(applied)
}

/// The background worker: applies pending rows every `every`, forever, and logs an error every
/// [`STATS_EVERY`] while permission changes wait too long. Spawn it once per server.
pub async fn run_worker(pool: PgPool, authz: std::sync::Arc<dyn Authz>, every: Duration) {
    let mut tick = tokio::time::interval(every);
    let mut stats_at = tokio::time::Instant::now() + STATS_EVERY;
    loop {
        tick.tick().await;
        loop {
            match apply_pending(&pool, authz.as_ref(), ROWS_PER_TENANT).await {
                // A tenant can have more rows than its bound.
                Ok(n) if n >= ROWS_PER_TENANT as usize => continue,
                Ok(_) => break,
                Err(e) => {
                    tracing::warn!(error = %e, "authz outbox worker failed");
                    break;
                }
            }
        }
        if tokio::time::Instant::now() >= stats_at {
            stats_at = tokio::time::Instant::now() + STATS_EVERY;
            match pending_stats(&pool).await {
                Ok(s) if s.oldest_age_seconds > PENDING_ALERT_SECONDS => tracing::error!(
                    pending = s.count,
                    set_aside = s.set_aside,
                    max_attempts = s.max_attempts,
                    oldest_age_seconds = s.oldest_age_seconds,
                    "permission changes wait in the authz outbox"
                ),
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "authz outbox stats failed"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::memory::MemoryAuthz;
    use super::super::{ObjectRef, Relationship, SubjectRef};
    use super::*;

    /// Makes a tenant row (no root node: the outbox needs only the tenant).
    pub(crate) async fn tenant(pool: &PgPool) -> TenantId {
        let t = TenantId::new();
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "insert into tenants (id, name, kind, created_kind, created_by) \
             values ($1, 'test', 'personal', 'user', $2)",
        )
        .bind(t.0)
        .bind(uuid::Uuid::now_v7())
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        t
    }

    /// A transaction in one tenant (row-level security).
    async fn ttx(pool: &PgPool, t: TenantId) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut tx = pool.begin().await.unwrap();
        set_tenant(&mut tx, t).await.unwrap();
        tx
    }

    fn viewer(node: &str, user: &str) -> RelationshipUpdate {
        RelationshipUpdate::Touch(Relationship {
            object: ObjectRef::new("node", node),
            relation: "viewer".into(),
            subject: SubjectRef::object(ObjectRef::new("user", user)),
        })
    }

    async fn sees(authz: &MemoryAuthz, node: &str, user: &str) -> bool {
        authz
            .check(
                &SubjectRef::object(ObjectRef::new("user", user)),
                "view",
                &ObjectRef::new("node", node),
                None,
            )
            .await
            .unwrap()
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn enqueue_then_apply(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = MemoryAuthz::default();
        let mut tx = ttx(&pool, t).await;
        let id = enqueue(&mut tx, t, &[viewer("n1", "u1")]).await.unwrap();
        tx.commit().await.unwrap();
        assert!(!sees(&authz, "n1", "u1").await);
        assert_eq!(pending_count(&pool).await.unwrap(), 1);
        let mut conn = ttx(&pool, t).await;
        assert_eq!(latest_token(&mut conn, t).await.unwrap(), None);
        drop(conn);

        let token = apply_after_commit(&pool, &authz, t, &[id]).await.unwrap();
        assert!(sees(&authz, "n1", "u1").await);
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        let mut conn = ttx(&pool, t).await;
        assert_eq!(
            latest_token(&mut conn, t).await.unwrap(),
            Some(token.clone())
        );
        // Applying again returns the stored token and writes nothing.
        let again = apply(&mut conn, &authz, t, id).await.unwrap();
        assert_eq!(again, token);
    }

    /// The freshness of a request (decision 0002-4): `PgFreshness` reads the tenant's newest
    /// applied token under row-level security, and only that tenant's. A connection that has
    /// not set the tenant sees no row, which is why `latest_token` alone is not enough.
    #[sqlx::test(migrations = "../../migrations")]
    async fn freshness_reads_the_tenant_token_under_rls(pool: PgPool) {
        use super::super::Freshness;
        let (t, other) = (tenant(&pool).await, tenant(&pool).await);
        let authz = MemoryAuthz::default();
        let fresh = PgFreshness::new(pool.clone());
        assert_eq!(fresh.tenant_token(t).await.unwrap(), None);
        let mut tx = ttx(&pool, t).await;
        let id = enqueue(&mut tx, t, &[viewer("n1", "u1")]).await.unwrap();
        tx.commit().await.unwrap();
        // Not applied yet: no token.
        assert_eq!(fresh.tenant_token(t).await.unwrap(), None);
        let token = apply_after_commit(&pool, &authz, t, &[id]).await.unwrap();
        assert_eq!(fresh.tenant_token(t).await.unwrap(), Some(token));
        assert_eq!(fresh.tenant_token(other).await.unwrap(), None);
        // Without `ruum.tenant_id` row-level security hides the row.
        let mut conn = pool.acquire().await.unwrap();
        assert_eq!(latest_token(&mut conn, t).await.unwrap(), None);
        drop(conn);
        // A lookup that fails is an error, never "no token".
        pool.close().await;
        assert!(fresh.tenant_token(t).await.is_err());
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn a_rolled_back_write_leaves_nothing(pool: PgPool) {
        let t = tenant(&pool).await;
        let mut tx = ttx(&pool, t).await;
        enqueue(&mut tx, t, &[viewer("n1", "u1")]).await.unwrap();
        tx.rollback().await.unwrap();
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn the_worker_applies_in_order(pool: PgPool) {
        let t1 = tenant(&pool).await;
        let t2 = tenant(&pool).await;
        let authz = MemoryAuthz::default();
        let mut tx1 = ttx(&pool, t1).await;
        enqueue(&mut tx1, t1, &[viewer("a", "u")]).await.unwrap();
        tx1.commit().await.unwrap();
        let mut tx2 = ttx(&pool, t2).await;
        enqueue(&mut tx2, t2, &[viewer("b", "u")]).await.unwrap();
        tx2.commit().await.unwrap();
        let del = match viewer("a", "u") {
            RelationshipUpdate::Touch(r) => RelationshipUpdate::Delete(r),
            d => d,
        };
        let mut tx1 = ttx(&pool, t1).await;
        enqueue(&mut tx1, t1, &[del]).await.unwrap();
        tx1.commit().await.unwrap();
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 3);
        // Touch then delete, in this order: the tuple is gone.
        assert!(!sees(&authz, "a", "u").await);
        assert!(sees(&authz, "b", "u").await);
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn a_failed_apply_stays_pending(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = MemoryAuthz::default();
        let bad = RelationshipUpdate::Touch(Relationship {
            object: ObjectRef::new("node", "n"),
            relation: "no_such_relation".into(),
            subject: SubjectRef::object(ObjectRef::new("user", "u")),
        });
        let mut tx = ttx(&pool, t).await;
        let id = enqueue(&mut tx, t, &[bad]).await.unwrap();
        tx.commit().await.unwrap();
        assert!(apply_after_commit(&pool, &authz, t, &[id]).await.is_none());
        assert_eq!(pending_count(&pool).await.unwrap(), 1);
        let mut conn = ttx(&pool, t).await;
        let (attempts, err): (i32, Option<String>) = sqlx::query_as(
            "select attempts, last_error from authz_outbox where tenant_id = $1 and id = $2",
        )
        .bind(t.0)
        .bind(id)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        assert_eq!(attempts, 1);
        assert!(err.unwrap().contains("no_such_relation"));
    }

    /// A failure is on the row that the engine refused, and that row is alone: the later row of
    /// the tenant is applied (card TREE-1; before, it waited behind the refused one for ever).
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_refusal_is_recorded_on_its_row_and_holds_nothing_back(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = MemoryAuthz::default();
        let bad = RelationshipUpdate::Touch(Relationship {
            object: ObjectRef::new("node", "n"),
            relation: "no_such_relation".into(),
            subject: SubjectRef::object(ObjectRef::new("user", "u")),
        });
        let mut tx = ttx(&pool, t).await;
        // The refused row also names a relationship that the engine takes.
        let head = enqueue(&mut tx, t, &[bad.clone(), viewer("n1", "u")])
            .await
            .unwrap();
        let later = enqueue(&mut tx, t, &[viewer("n2", "u")]).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(pending_stats(&pool).await.unwrap().count, 2);
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        assert!(sees(&authz, "n1", "u").await);
        assert!(sees(&authz, "n2", "u").await);
        assert!(
            apply_after_commit(&pool, &authz, t, &[later])
                .await
                .is_some()
        );
        // The refused row waits for its time: no second try in the calls above and below.
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        let mut conn = ttx(&pool, t).await;
        let (attempts, err, updates, parked): (i32, Option<String>, serde_json::Value, bool) =
            sqlx::query_as(
                "select attempts, last_error, updates, retry_at > now() from authz_outbox \
                 where tenant_id = $1 and id = $2",
            )
            .bind(t.0)
            .bind(head)
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        drop(conn);
        assert_eq!(attempts, 1);
        assert!(err.unwrap().contains("no_such_relation"));
        assert_eq!(updates, serde_json::to_value([bad]).unwrap());
        assert!(parked);
        let stats = pending_stats(&pool).await.unwrap();
        assert_eq!(
            (stats.count, stats.max_attempts, stats.set_aside),
            (1, 1, 1)
        );
        assert!(stats.oldest_age_seconds >= 0.0);
    }

    fn off(u: RelationshipUpdate) -> RelationshipUpdate {
        match u {
            RelationshipUpdate::Touch(r) | RelationshipUpdate::Delete(r) => {
                RelationshipUpdate::Delete(r)
            }
        }
    }

    fn tenant_rel(relation: &str, user: &str) -> RelationshipUpdate {
        RelationshipUpdate::Touch(Relationship {
            object: ObjectRef::new("tenant", "t"),
            relation: relation.into(),
            subject: SubjectRef::object(ObjectRef::new("user", user)),
        })
    }

    /// What [`Picky`] answers to a write that touches a relationship whose text holds a word.
    #[derive(Clone, Copy, PartialEq)]
    enum Answer {
        Refuse,
        Away,
    }

    /// An engine that does not take some touches.
    #[derive(Default)]
    struct Picky {
        inner: MemoryAuthz,
        not: std::sync::Mutex<Option<(String, Answer)>>,
    }

    impl Picky {
        fn new(word: &str, answer: Answer) -> Self {
            Self {
                not: std::sync::Mutex::new(Some((word.into(), answer))),
                ..Self::default()
            }
        }

        fn heal(&self) {
            *self.not.lock().unwrap() = None;
        }
    }

    #[async_trait::async_trait]
    impl Authz for Picky {
        async fn check(
            &self,
            subject: &SubjectRef,
            permission: &str,
            object: &ObjectRef,
            at_least: Option<&ConsistencyToken>,
        ) -> Result<bool> {
            self.inner
                .check(subject, permission, object, at_least)
                .await
        }
        async fn check_bulk(
            &self,
            subject: &SubjectRef,
            permission: &str,
            objects: &[ObjectRef],
        ) -> Result<Vec<bool>> {
            self.inner.check_bulk(subject, permission, objects).await
        }
        async fn write(&self, updates: Vec<RelationshipUpdate>) -> Result<ConsistencyToken> {
            let not = self.not.lock().unwrap().clone();
            if let Some((word, answer)) = not
                && updates.iter().any(
                    |u| matches!(u, RelationshipUpdate::Touch(r) if r.to_string().contains(&word)),
                )
            {
                return Err(match answer {
                    Answer::Refuse => Error::EngineRefused(format!("no {word}")),
                    Answer::Away => Error::Internal("the engine is away".into()),
                });
            }
            self.inner.write(updates).await
        }
        async fn read(&self, object: &ObjectRef) -> Result<Vec<Relationship>> {
            self.inner.read(object).await
        }
    }

    async fn put(pool: &PgPool, t: TenantId, updates: &[RelationshipUpdate]) -> i64 {
        let mut tx = ttx(pool, t).await;
        let id = enqueue(&mut tx, t, updates).await.unwrap();
        tx.commit().await.unwrap();
        id
    }

    /// Makes every row due now, as the time does.
    async fn all_due(pool: &PgPool, t: TenantId) {
        let mut tx = ttx(pool, t).await;
        sqlx::query("update authz_outbox set retry_at = null where tenant_id = $1")
            .bind(t.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// A revocation behind a refused row takes effect, and the late try of the refused row does
    /// not bring back what a later row took away.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_late_try_never_brings_back_a_revoked_right(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("node:late", Answer::Refuse);
        put(&pool, t, &[viewer("n1", "u")]).await;
        put(&pool, t, &[viewer("late", "u"), viewer("late", "v")]).await;
        let revoked = put(
            &pool,
            t,
            &[off(viewer("n1", "u")), off(viewer("late", "u"))],
        )
        .await;
        assert!(
            apply_after_commit(&pool, &authz, t, &[revoked])
                .await
                .is_some()
        );
        assert!(!sees(&authz.inner, "n1", "u").await);
        assert_eq!(pending_count(&pool).await.unwrap(), 1);
        // The engine takes the row now: the right that nobody revoked comes, the other does not.
        authz.heal();
        all_due(&pool, t).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        assert!(sees(&authz.inner, "late", "v").await);
        assert!(!sees(&authz.inner, "late", "u").await);
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
    }

    /// A refused row whose every update a later row replaced has nothing left to do: it ends.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_refused_row_ends_when_later_rows_replaced_it(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("node:late", Answer::Refuse);
        put(&pool, t, &[viewer("late", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        put(&pool, t, &[off(viewer("late", "u"))]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 2);
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
    }

    /// The refused update takes rights away ("can view" instead of "manages everything"): the
    /// membership of its own row and the grants of later rows wait, revocations do not.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_refused_narrowing_touch_holds_grants_but_no_revocation(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("content_viewer", Answer::Refuse);
        put(&pool, t, &[viewer("n1", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        put(
            &pool,
            t,
            &[tenant_rel("member", "m"), tenant_rel("content_viewer", "m")],
        )
        .await;
        put(&pool, t, &[viewer("n2", "u"), off(viewer("n1", "u"))]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        let members = || async {
            let mut v: Vec<String> = authz
                .inner
                .read(&ObjectRef::new("tenant", "t"))
                .await
                .unwrap()
                .into_iter()
                .map(|r| r.relation)
                .collect();
            v.sort();
            v
        };
        assert!(members().await.is_empty(), "no member without the limit");
        assert!(!sees(&authz.inner, "n1", "u").await, "revoked at once");
        assert!(!sees(&authz.inner, "n2", "u").await, "the grant waits");
        // The rule also holds in a later pass, while the refused row is not due.
        put(&pool, t, &[viewer("n3", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 0);
        assert!(!sees(&authz.inner, "n3", "u").await);
        authz.heal();
        all_due(&pool, t).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 3);
        assert_eq!(members().await, ["content_viewer", "member"]);
        assert!(sees(&authz.inner, "n2", "u").await);
        assert!(sees(&authz.inner, "n3", "u").await);
        assert!(!sees(&authz.inner, "n1", "u").await);
    }

    /// The rows behind a hold go in their order when it ends, also when their own times differ: a
    /// move into a shared folder never takes effect without the later move out of it.
    #[sqlx::test(migrations = "../../migrations")]
    async fn the_end_of_a_hold_makes_the_waiting_rows_due(pool: PgPool) {
        let parent = |of: &str| {
            RelationshipUpdate::Touch(Relationship {
                object: ObjectRef::new("node", "n"),
                relation: "parent".into(),
                subject: SubjectRef::object(ObjectRef::new("node", of)),
            })
        };
        let t = tenant(&pool).await;
        let authz = Picky::new("content_viewer", Answer::Refuse);
        put(&pool, t, &[parent("p0"), viewer("shared", "u")]).await;
        let hold = put(&pool, t, &[tenant_rel("content_viewer", "q")]).await;
        put(&pool, t, &[off(parent("p0")), parent("shared")]).await;
        let last = put(&pool, t, &[off(parent("shared")), parent("p2")]).await;
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 1);
        // The hold and the first move are due; the time of the second move is later.
        authz.heal();
        let mut tx = ttx(&pool, t).await;
        sqlx::query(
            "update authz_outbox set retry_at = case when id = $2 then now() + interval '10 min' \
             else now() end where tenant_id = $1 and applied_at is null",
        )
        .bind(t.0)
        .bind(last)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let done = apply_after_commit(&pool, &authz, t, &[hold]).await;
        assert!(done.is_some());
        // The next round of the worker takes both moves.
        assert_eq!(apply_pending(&pool, &authz, 100).await.unwrap(), 2);
        assert!(!sees(&authz.inner, "n", "u").await);
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
    }

    /// RELIABILITY-4: a tenant whose rows fail and fill the bound does not take the turn of
    /// another tenant.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_stuck_tenant_never_blocks_another(pool: PgPool) {
        let (stuck, other) = (tenant(&pool).await, tenant(&pool).await);
        let authz = Picky::new("node:stuck", Answer::Away);
        for i in 0..4 {
            put(&pool, stuck, &[viewer(&format!("stuck{i}"), "u")]).await;
        }
        put(&pool, other, &[viewer("fine", "u")]).await;
        assert_eq!(apply_pending(&pool, &authz, 3).await.unwrap(), 1);
        assert!(sees(&authz.inner, "fine", "u").await);
        // "Away" keeps the order and the rows as they are.
        assert_eq!(pending_stats(&pool).await.unwrap().set_aside, 0);
        authz.heal();
        assert_eq!(apply_pending(&pool, &authz, 3).await.unwrap(), 3);
        assert_eq!(apply_pending(&pool, &authz, 3).await.unwrap(), 1);
    }

    /// One row with more updates than SpiceDB takes in one write, and with repeats (AUTHZ-1).
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_long_row_with_repeats_is_applied(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = MemoryAuthz::default();
        let mut updates: Vec<_> = (0..1200).map(|i| viewer(&format!("n{i}"), "u")).collect();
        updates.extend(updates.clone());
        let id = put(&pool, t, &updates).await;
        assert!(apply_after_commit(&pool, &authz, t, &[id]).await.is_some());
        assert_eq!(authz.all().len(), 1200);
        assert_eq!(pending_count(&pool).await.unwrap(), 0);
    }

    /// A later row that waits as well keeps an older row from giving a right that it names; a
    /// touch that takes rights away stays in the older row.
    #[test]
    fn a_waiting_row_takes_older_grants_over() {
        let limit = tenant_rel("content_viewer", "m");
        let mut waiting = vec![Waiting {
            row: 1,
            left: vec![viewer("n1", "u"), viewer("n2", "u"), limit.clone()],
            changed: false,
            tried: None,
        }];
        drop_older_grants(&mut waiting, &[off(viewer("n3", "u"))]);
        assert!(!waiting[0].changed);
        drop_older_grants(&mut waiting, &[off(viewer("n1", "u")), off(limit.clone())]);
        assert_eq!(waiting[0].left, [viewer("n2", "u"), limit]);
        assert!(waiting[0].changed);
        assert!(holds_grants_back(&waiting[0].left));
    }

    /// The same through the store. Row 1 waits only because row 0 held it back. Row 2 then limits
    /// the same person, and the engine refuses the limit. Row 1 is due before row 2 and must not
    /// give the membership without the limit.
    #[sqlx::test(migrations = "../../migrations")]
    async fn an_older_waiting_row_gives_nothing_that_a_newer_one_limits(pool: PgPool) {
        let t = tenant(&pool).await;
        let authz = Picky::new("content_viewer", Answer::Refuse);
        let zero = put(&pool, t, &[tenant_rel("content_viewer", "q")]).await;
        let one = put(&pool, t, &[tenant_rel("member", "m")]).await;
        put(
            &pool,
            t,
            &[tenant_rel("member", "m"), tenant_rel("content_viewer", "m")],
        )
        .await;
        apply_pending(&pool, &authz, 100).await.unwrap();
        // Row 0 is done, so it holds nothing back, and row 1 is due before row 2.
        let mut tx = ttx(&pool, t).await;
        sqlx::query(
            "update authz_outbox set applied_at = now(), retry_at = null \
             where tenant_id = $1 and id = $2",
        )
        .bind(t.0)
        .bind(zero)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query("update authz_outbox set retry_at = null where tenant_id = $1 and id = $2")
            .bind(t.0)
            .bind(one)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        apply_pending(&pool, &authz, 100).await.unwrap();
        let rels = authz.inner.read(&ObjectRef::new("tenant", "t")).await;
        assert!(rels.unwrap().is_empty(), "no member without the limit");
        // Row 1 ended without a write, so it has no token; it does not hide an older one.
        let mut tx = ttx(&pool, t).await;
        let zed = "update authz_outbox set zed_token = 'old' where tenant_id = $1 and id = $2";
        sqlx::query(zed)
            .bind(t.0)
            .bind(zero)
            .execute(&mut *tx)
            .await
            .unwrap();
        let newest = latest_token(&mut tx, t).await.unwrap();
        assert_eq!(newest, Some(ConsistencyToken("old".into())));
    }

    #[test]
    fn the_wait_after_a_refusal_doubles_to_a_limit() {
        assert_eq!(backoff_seconds(1), 30);
        assert_eq!(backoff_seconds(2), 60);
        assert_eq!(backoff_seconds(5), 480);
        assert_eq!(backoff_seconds(6), LONGEST_RETRY_SECONDS);
        assert_eq!(backoff_seconds(i32::MAX), LONGEST_RETRY_SECONDS);
    }
}
