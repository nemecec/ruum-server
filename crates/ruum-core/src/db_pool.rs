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
    sqlx::query(
        "select set_config('ruum.tenant_id', $1, true), \
                set_config('statement_timeout', $2, true), \
                set_config('lock_timeout', $3, true)",
    )
    .bind(tenant.0.to_string())
    .bind(pg_ms(statement_timeout))
    .bind(pg_ms(lock_timeout))
    .execute(&mut *tx)
    .await?;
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
}
