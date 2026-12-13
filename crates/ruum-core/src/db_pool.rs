//! Database-level timeouts on the core Postgres pool for public queries (card PUBQ-2, backlog
//! T-247).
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
//!
//! Timeouts for the whole core pool (every role and connection) stay open in backlog T-247: they
//! need values chosen by measurement.

use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::TenantId;
use sqlx::{PgPool, Postgres, Transaction};
use std::time::Duration;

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
