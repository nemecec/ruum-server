//! Database-level timeouts on the core Postgres pool (cards PUBQ-2 and CORE-3, backlog T-247
//! and T-259).
//!
//! # Every connection of the core pool
//!
//! [`core_options`] puts three limits on each connection of the pool that `ruum-server` opens
//! (in the start-up packet, so no statement runs without them), and the side pools of the stores
//! inherit them with `pool.connect_options()`:
//!
//! | Setting | Value | What it ends |
//! |---|---|---|
//! | `statement_timeout` | [`CORE_STATEMENT_TIMEOUT`] | a statement that never ends |
//! | `lock_timeout` | [`CORE_LOCK_TIMEOUT`] | a wait for a lock whose holder never ends |
//! | `idle_in_transaction_session_timeout` | [`CORE_IDLE_TIMEOUT`] | a transaction whose holder stalls or is gone |
//!
//! So the final write of an automatic release, a cleanup write or a person's publish always
//! gets an answer from Postgres, and nothing keeps an app's live switch for ever. Postgres ends
//! the statement, never the core: a cut statement is rolled back for certain, so there is no
//! uncertain commit. A `COMMIT` is never cut: Postgres turns the statement timer off before it
//! commits (`finish_xact_command`), and its lock waits come before the commit record. A client sees `503 unavailable` with `Retry-After`
//! ([`crate::error::Error::to_api`]), and the log line of the request has the SQLSTATE.
//!
//! The values come from a measurement (`nodes::statement_times_tests`; the numbers are at the
//! constants). What needs more gets it:
//!
//! - **Migrations** run without the three limits (`ruum-server migrate`, [`lift_all`]).
//! - **Maintenance** (the identity sweep, the content maintenance of a tenant) works on whole
//!   tables: [`MAINTENANCE_STATEMENT_TIMEOUT`], through [`with_maintenance_timeouts`].
//! - **Holders**: a transaction that is idle on purpose because it guards work outside the
//!   database. The lock pools of the stores use [`holder_options`]; a holder on the core pool
//!   (a provider delivery, a mail, the database role lock of a tenant, the purge of a folder)
//!   calls [`hold_while_idle`]. An idle limit there would free the lock while the work goes on.
//! - **Exports and copies of databases** run on the data cluster, not here.
//!
//! Code with a tighter limit of its own (`tenants::hold`, the report rows, the workspace limits)
//! sets it for its transaction, as before.
//!
//! # Public queries
//!
//! The core-pool work of `queryPublicDatabase` that a visitor can start without signing in (the
//! publication lookup in `PgPublicationStore::published_database` and the shared rate limits of
//! `PgPublicQueryLimiter`) runs in a transaction with transaction-local `statement_timeout` and
//! `lock_timeout` ([`begin_tenant_with_timeout`], `set_config(..., true)`), so a slow statement or
//! a lock wait cannot hold a core pool connection longer than the public query's limit. The
//! settings reset when the transaction ends; other users of the pool keep their own settings.
//!
//! The other core-pool reads of a public query (tenant settings, database metadata, column
//! classes, restore state, tenant keys) open their transactions with
//! `journal::postgres::begin_tenant`. [`with_public_core_timeouts`] runs the public path in a
//! task-local scope, and `begin_tenant` inside that scope sets the same transaction-local
//! timeouts (Kimi review of PUBQ-2, finding 2). Work moved to another task (`tokio::spawn`) leaves
//! the scope.

use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::TenantId;
use sqlx::postgres::PgConnectOptions;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use std::time::Duration;

/// The longest statement on a connection of the core pool.
///
/// Measured on the build server (2026-12-22, `nodes::statement_times_tests`: one space with
/// 200,000 files, 600,000 versions and 400,000 completed uploads, a grant and a revoked share link
/// on each file, a million idempotency keys, an unoptimised build of the core; other work ran on
/// the server, so the times are rough): the longest are two steps of the purge of a folder with
/// all 200,000 files, the delete of the nodes (77 s) and of the versions (46 s); then the trash of
/// that folder (11 s) and the identity sweep (4.6 s). The limit equals the time that a request has
/// (`RUUM_REQUEST_TIMEOUT_SECONDS`, 120 s): no request loses a statement that could still have
/// answered it.
///
/// Two things do not fit, and did not fit in a request before this limit:
///
/// - **A search inside a folder of 200,000 files** (`search/postgres.rs`, `within`): its time grows
///   with the square of the size once Postgres takes the generic plan. It ran for over 3 minutes
///   without a limit; now it ends here. With 20,000 files the whole search takes 1.9 s.
/// - **The whole purge of a very large folder**: 278 s for 200,000 files, 13 s for 20,000. No
///   statement of it was cut, but the request ends first; then the purge is rolled back and the
///   content stays in the trash. A folder with many more files can also lose the delete of the
///   nodes to this limit. The purge needs the indexes of migrations 0055 to 0069: without them
///   Postgres scans a table for each deleted row (`nodes::purge_index_tests` checks every such
///   key). Without 0055 to 0057 the delete of the versions alone took 64 s for 10,000 files and
///   273 s for 20,000; without 0058 and 0059 the delete of the nodes was cut here for 20,000 files
///   with two completed uploads each; without 0060 to 0069 the purge of 20,000 files that are
///   shared took 86 s.
pub const CORE_STATEMENT_TIMEOUT: Duration = Duration::from_secs(120);
/// The longest wait for a lock on a connection of the core pool.
///
/// The writes of one tenant wait for each other at its journal counter. The longest holder is a
/// copy: 17.7 s for 2,000 nodes (an unoptimised build), so about 90 s for the most nodes of one
/// copy (10,000). Shorter than [`CORE_STATEMENT_TIMEOUT`], so a wait ends as a wait.
pub const CORE_LOCK_TIMEOUT: Duration = Duration::from_secs(100);
/// The longest time a transaction of the core pool may wait for its own client. The work between
/// two statements is one call to the relationship engine (at most 10 s) or to the key service
/// (10 s), and a few of them at most; the same value as the limit lock of a tenant
/// (`tenants::postgres` `LIMIT_HOLD_IDLE`). What takes longer is a holder ([`hold_while_idle`]):
/// the purge of 200,000 files was idle for more than two minutes.
pub const CORE_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest statement of a maintenance job. It reads or deletes rows of a whole space or of
/// all spaces, has no person waiting, and starts again every hour. Measured with the data of
/// [`CORE_STATEMENT_TIMEOUT`]: 3.0 s to delete a million expired idempotency keys, 2.6 s to read
/// the versions of the space. The margin is wide on purpose: a sweep that is cut deletes
/// nothing, and the next one has more to delete.
pub const MAINTENANCE_STATEMENT_TIMEOUT: Duration = Duration::from_secs(600);

/// `options` with the limits of the core pool (module docs). They win over the same settings in
/// the `options` of the URL.
pub fn core_options(options: PgConnectOptions) -> PgConnectOptions {
    limited(
        options,
        CORE_STATEMENT_TIMEOUT,
        CORE_LOCK_TIMEOUT,
        CORE_IDLE_TIMEOUT,
    )
}

fn limited(
    options: PgConnectOptions,
    statement: Duration,
    lock: Duration,
    idle: Duration,
) -> PgConnectOptions {
    options.options([
        ("statement_timeout", pg_ms(statement)),
        ("lock_timeout", pg_ms(lock)),
        ("idle_in_transaction_session_timeout", pg_ms(idle)),
    ])
}

/// The options of a pool whose transactions hold a lock while their holder works elsewhere (the
/// live switch, the site locks, the migration locks): those of `pool` without the idle limit.
pub fn holder_options(pool: &PgPool) -> PgConnectOptions {
    (*pool.connect_options())
        .clone()
        .options([("idle_in_transaction_session_timeout", "0")])
}

/// Lifts the idle limit for the open transaction of `conn`: it guards work outside the database
/// (module docs, "Holders"). Its statements and lock waits keep their limits.
pub async fn hold_while_idle(conn: &mut PgConnection) -> Result<()> {
    sqlx::query("set local idle_in_transaction_session_timeout = 0")
        .execute(conn)
        .await?;
    Ok(())
}

/// Lifts the three limits for the whole session of `conn`: the migration step only.
pub async fn lift_all(conn: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query(
        "select set_config('statement_timeout', '0', false), \
                set_config('lock_timeout', '0', false), \
                set_config('idle_in_transaction_session_timeout', '0', false)",
    )
    .execute(conn)
    .await?;
    Ok(())
}

tokio::task_local! {
    /// The `statement_timeout` of the maintenance job that runs in this task.
    static MAINTENANCE: Duration;
}

/// Runs a maintenance job: every transaction that it opens with `journal::postgres::begin_tenant`
/// or marks with [`apply_maintenance_timeout`] gets [`MAINTENANCE_STATEMENT_TIMEOUT`]. Work moved
/// to another task (`tokio::spawn`) leaves the scope.
pub async fn with_maintenance_timeouts<F: std::future::Future>(fut: F) -> F::Output {
    MAINTENANCE.scope(MAINTENANCE_STATEMENT_TIMEOUT, fut).await
}

/// Inside [`with_maintenance_timeouts`], gives the open transaction the longer statement limit;
/// outside it does nothing.
pub async fn apply_maintenance_timeout(conn: &mut PgConnection) -> Result<()> {
    if let Ok(limit) = MAINTENANCE.try_with(|t| *t) {
        sqlx::query("select set_config('statement_timeout', $1, true)")
            .bind(pg_ms(limit))
            .execute(conn)
            .await?;
    }
    Ok(())
}

/// Per-transaction `statement_timeout` for public-query metadata and limiter calls on the core
/// pool (matches `PUBLIC_MAX_TIMEOUT_MS` = 2 s).
pub const PUBLIC_CORE_STATEMENT_TIMEOUT: Duration = Duration::from_secs(2);
/// Per-transaction `lock_timeout` for public-query metadata and limiter calls on the core pool
/// (1 s).
pub const PUBLIC_CORE_LOCK_TIMEOUT: Duration = Duration::from_secs(1);

tokio::task_local! {
    /// The `(statement_timeout, lock_timeout)` of the public query path in this task.
    static PUBLIC_CORE_TIMEOUTS: (Duration, Duration);
}

/// Runs `fut` so that every tenant transaction it opens with `journal::postgres::begin_tenant`
/// carries [`PUBLIC_CORE_STATEMENT_TIMEOUT`] and [`PUBLIC_CORE_LOCK_TIMEOUT`].
pub async fn with_public_core_timeouts<F: std::future::Future>(fut: F) -> F::Output {
    PUBLIC_CORE_TIMEOUTS
        .scope(
            (PUBLIC_CORE_STATEMENT_TIMEOUT, PUBLIC_CORE_LOCK_TIMEOUT),
            fut,
        )
        .await
}

/// The public timeouts of the current task, when it runs inside [`with_public_core_timeouts`].
pub fn scoped_public_core_timeouts() -> Option<(Duration, Duration)> {
    PUBLIC_CORE_TIMEOUTS.try_with(|t| *t).ok()
}

/// Inside [`with_public_core_timeouts`], sets the public `statement_timeout` and `lock_timeout`
/// on an open transaction; outside it does nothing. For the stores that open their transactions
/// without `journal::postgres::begin_tenant` (the identity area: the session lookup of the
/// optional sign-in on the public route, Kimi re-check 2 of PUBQ-2).
pub async fn apply_scoped_public_timeouts(tx: &mut Transaction<'static, Postgres>) -> Result<()> {
    if let Some((statement, lock)) = scoped_public_core_timeouts() {
        sqlx::query(
            "select set_config('statement_timeout', $1, true), \
                    set_config('lock_timeout', $2, true)",
        )
        .bind(pg_ms(statement))
        .bind(pg_ms(lock))
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Sets `ruum.tenant_id` and the transaction-local `statement_timeout` and `lock_timeout` on an
/// open transaction.
pub async fn set_tenant_with_timeout(
    tx: &mut Transaction<'static, Postgres>,
    tenant: TenantId,
    statement_timeout: Duration,
    lock_timeout: Duration,
) -> Result<()> {
    sqlx::query(
        "select set_config('ruum.tenant_id', $1, true), \
                set_config('statement_timeout', $2, true), \
                set_config('lock_timeout', $3, true)",
    )
    .bind(tenant.0.to_string())
    .bind(pg_ms(statement_timeout))
    .bind(pg_ms(lock_timeout))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Formats `d` as Postgres milliseconds (`>= 1ms`, clamped to `i32::MAX`) so a zero duration can
/// never accidentally disable a timeout.
fn pg_ms(d: Duration) -> String {
    let ms = d.as_millis().clamp(1, i32::MAX as u128);
    format!("{ms}ms")
}

/// Opens a tenant-scoped transaction (`ruum.tenant_id` set) with transaction-local
/// `statement_timeout` and `lock_timeout`.
pub async fn begin_tenant_with_timeout(
    pool: &PgPool,
    tenant: TenantId,
    statement_timeout: Duration,
    lock_timeout: Duration,
) -> Result<Transaction<'static, Postgres>> {
    let mut tx = pool.begin().await?;
    set_tenant_with_timeout(&mut tx, tenant, statement_timeout, lock_timeout).await?;
    Ok(tx)
}

/// Whether `err` is a Postgres `statement_timeout` (`57014`) or `lock_timeout` (`55P03`).
pub fn is_timeout_error(err: &sqlx::Error) -> bool {
    let sqlx::Error::Database(db) = err else {
        return false;
    };
    let msg = db.message();
    match db.code().as_deref() {
        Some("57014") => msg.contains("statement timeout"),
        Some("55P03") => msg.contains("lock timeout"),
        _ => false,
    }
}

/// Maps a core-pool timeout error on the public query path to `504 statement_timeout`; leaves all
/// other errors unchanged.
pub fn map_public_timeout(err: Error) -> Error {
    match &err {
        Error::Database(db_err) if is_timeout_error(db_err) => Error::Api(
            ApiError::new(
                ErrorCode::StatementTimeout,
                "the public database query timed out",
            )
            .with_hint("retry or simplify the query"),
        ),
        _ => err,
    }
}

#[cfg(test)]
mod core_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use sqlx::{Connection as _, Row};

    #[test]
    fn pg_ms_clamps_zero_to_one_ms() {
        assert_eq!(pg_ms(Duration::ZERO), "1ms");
        assert_eq!(pg_ms(Duration::from_millis(250)), "250ms");
        assert_eq!(pg_ms(Duration::from_secs(2)), "2000ms");
    }

    /// T-247: a public-query transaction on the core pool carries its own `statement_timeout`
    /// and `lock_timeout`; a slow statement and a lock wait are killed by Postgres and map to
    /// `504 statement_timeout`; the connection returns to the pool with its own settings.
    #[sqlx::test(migrations = "../../migrations")]
    async fn public_core_transaction_enforces_statement_and_lock_timeouts(
        _opts: PgPoolOptions,
        connect: PgConnectOptions,
    ) {
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(connect.clone())
            .await
            .expect("connect pool");
        let before = sqlx::query(
            "select current_setting('statement_timeout') as st, \
                    current_setting('lock_timeout') as lt",
        )
        .fetch_one(&pool)
        .await
        .expect("read settings");
        let (st0, lt0): (String, String) = (before.get("st"), before.get("lt"));

        let tenant = TenantId::new();
        let mut tx = begin_tenant_with_timeout(
            &pool,
            tenant,
            Duration::from_millis(250),
            Duration::from_millis(200),
        )
        .await
        .expect("begin tenant with timeout");
        let row = sqlx::query(
            "select current_setting('statement_timeout') as st, \
                    current_setting('lock_timeout') as lt, \
                    current_setting('ruum.tenant_id') as t",
        )
        .fetch_one(&mut *tx)
        .await
        .expect("read tx settings");
        assert_eq!(row.get::<String, _>("st"), "250ms");
        assert_eq!(row.get::<String, _>("lt"), "200ms");
        assert_eq!(row.get::<String, _>("t"), tenant.0.to_string());

        // A slow statement is killed by statement_timeout (57014).
        let err = sqlx::query("select pg_sleep(5)")
            .execute(&mut *tx)
            .await
            .expect_err("pg_sleep(5) must be killed by statement_timeout");
        assert!(
            is_timeout_error(&err),
            "expected statement timeout, got {err}"
        );
        assert_eq!(
            map_public_timeout(Error::Database(err)).to_api().code,
            ErrorCode::StatementTimeout
        );
        drop(tx);

        // A lock wait is killed by lock_timeout (55P03) while another connection holds the lock.
        let lock_key: i64 = 0x7275_756d_0000_0247;
        let mut holder = sqlx::PgConnection::connect_with(&connect)
            .await
            .expect("holder conn");
        sqlx::query("select pg_advisory_lock($1)")
            .bind(lock_key)
            .execute(&mut holder)
            .await
            .expect("take advisory lock");
        let mut tx = begin_tenant_with_timeout(
            &pool,
            tenant,
            Duration::from_secs(5),
            Duration::from_millis(200),
        )
        .await
        .expect("begin tenant with timeout");
        let lock_err = sqlx::query("select pg_advisory_xact_lock($1)")
            .bind(lock_key)
            .execute(&mut *tx)
            .await
            .expect_err("advisory lock wait must be killed by lock_timeout");
        assert!(
            is_timeout_error(&lock_err),
            "expected lock timeout, got {lock_err}"
        );
        assert_eq!(
            map_public_timeout(Error::Database(lock_err)).to_api().code,
            ErrorCode::StatementTimeout
        );
        drop(tx);
        let _ = holder.close().await;

        // The connection goes back to the pool with its own settings, not the local ones.
        let after = sqlx::query(
            "select current_setting('statement_timeout') as st, \
                    current_setting('lock_timeout') as lt",
        )
        .fetch_one(&pool)
        .await
        .expect("read settings after tx");
        assert_eq!(after.get::<String, _>("st"), st0);
        assert_eq!(after.get::<String, _>("lt"), lt0);
        pool.close().await;
    }
    async fn timeouts_of(tx: &mut Transaction<'static, Postgres>) -> (String, String) {
        let row = sqlx::query(
            "select current_setting('statement_timeout') as st, \
                    current_setting('lock_timeout') as lt",
        )
        .fetch_one(&mut **tx)
        .await
        .expect("read settings");
        (row.get("st"), row.get("lt"))
    }

    /// Kimi review of PUBQ-2, finding 2: inside `with_public_core_timeouts`, every tenant
    /// transaction of `journal::postgres::begin_tenant` (so every store read of the public path,
    /// here the column classes) carries the public timeouts; a read blocked by a held lock ends
    /// with `504 statement_timeout` after the lock timeout. Outside the scope nothing changes.
    #[sqlx::test(migrations = "../../migrations")]
    async fn public_scope_puts_timeouts_on_every_tenant_transaction(
        _opts: PgPoolOptions,
        connect: PgConnectOptions,
    ) {
        use crate::databases::classes::ColumnStore as _;
        use crate::journal::postgres::begin_tenant;
        let pool = PgPoolOptions::new()
            .max_connections(2)
            .connect_with(connect.clone())
            .await
            .expect("connect pool");
        let tenant = TenantId::new();
        let mut tx = begin_tenant(&pool, tenant).await.expect("begin");
        let (_, outside_lock) = timeouts_of(&mut tx).await;
        assert_ne!(outside_lock, "1s");
        drop(tx);

        let inside = with_public_core_timeouts(async {
            assert!(scoped_public_core_timeouts().is_some());
            let mut tx = begin_tenant(&pool, tenant).await.expect("begin");
            timeouts_of(&mut tx).await
        })
        .await;
        assert_eq!(inside, ("2s".to_string(), "1s".to_string()));
        assert!(scoped_public_core_timeouts().is_none());

        // A column-class read waits on a lock held by another connection: the public scope ends
        // it after the lock timeout.
        let mut holder = sqlx::PgConnection::connect_with(&connect)
            .await
            .expect("holder conn");
        sqlx::query("begin")
            .execute(&mut holder)
            .await
            .expect("begin holder");
        sqlx::query("lock table database_columns in access exclusive mode")
            .execute(&mut holder)
            .await
            .expect("lock database_columns");
        let store = crate::databases::classes::postgres::PgColumnStore::new(pool.clone());
        let started = std::time::Instant::now();
        let err = with_public_core_timeouts(store.list(tenant, crate::ids::NodeId::new()))
            .await
            .expect_err("a blocked read must time out");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(
            map_public_timeout(err).to_api().code,
            ErrorCode::StatementTimeout
        );
        let _ = sqlx::query("rollback").execute(&mut holder).await;
        let _ = holder.close().await;
        pool.close().await;
    }
}
