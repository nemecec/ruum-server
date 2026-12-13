//! Database-level timeouts on the core Postgres pool (card PUBQ-2, backlog T-247).
//!
//! Every serving connection of the core pool gets session defaults for `statement_timeout`,
//! `lock_timeout` and `idle_in_transaction_session_timeout` at connect time (in the Postgres
//! startup packet, via [`apply_timeouts`]), so a hung statement, lock wait or abandoned
//! transaction can never hold a connection or an app's live switch indefinitely.
//!
//! Public-query operations on the core pool (`PgPublicationStore::published_database`,
//! `PgPublicQueryLimiter`) additionally tighten `statement_timeout` and `lock_timeout`
//! transaction-locally (`SET LOCAL` via `set_config(..., true)`) with
//! [`begin_tenant_with_timeout`] so a slow query or lock contention cannot hold a core pool
//! connection longer than the public query's limit.

use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::TenantId;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use std::str::FromStr;
use std::time::Duration;

/// Default session `statement_timeout` on the core pool (30 s; provisional, backlog T-247).
pub const DEFAULT_STATEMENT_TIMEOUT: Duration = Duration::from_secs(30);
/// Default session `lock_timeout` on the core pool (10 s; provisional, backlog T-247).
pub const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(10);
/// Default `idle_in_transaction_session_timeout` on the core pool (60 s; provisional, T-247).
pub const DEFAULT_IDLE_IN_TRANSACTION_TIMEOUT: Duration = Duration::from_secs(60);

/// Tight per-transaction `statement_timeout` for public-query metadata and limiter calls on the
/// core pool (matches `PUBLIC_MAX_TIMEOUT_MS` = 2 s).
pub const PUBLIC_CORE_STATEMENT_TIMEOUT: Duration = Duration::from_secs(2);
/// Tight per-transaction `lock_timeout` for public-query metadata and limiter calls on the core
/// pool (1 s).
pub const PUBLIC_CORE_LOCK_TIMEOUT: Duration = Duration::from_secs(1);

/// Session-level timeout settings applied to every connection of the core Postgres pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CorePoolTimeouts {
    pub statement_timeout: Duration,
    pub lock_timeout: Duration,
    pub idle_in_transaction_timeout: Duration,
}

impl Default for CorePoolTimeouts {
    fn default() -> Self {
        Self {
            statement_timeout: DEFAULT_STATEMENT_TIMEOUT,
            lock_timeout: DEFAULT_LOCK_TIMEOUT,
            idle_in_transaction_timeout: DEFAULT_IDLE_IN_TRANSACTION_TIMEOUT,
        }
    }
}

/// Formats `d` as Postgres milliseconds (`>= 1ms`, clamped to `i32::MAX`) so a zero duration can
/// never accidentally disable a timeout.
fn pg_ms(d: Duration) -> String {
    let ms = d.as_millis().clamp(1, i32::MAX as u128);
    format!("{ms}ms")
}

/// Attaches `statement_timeout`, `lock_timeout` and `idle_in_transaction_session_timeout` to
/// `opts` in the Postgres startup packet.
///
/// Setting them as startup options means every connection acquired from the pool carries these
/// limits without an extra round-trip, and `SET LOCAL ... TO DEFAULT` returns to these limits
/// rather than disabling them.
pub fn apply_timeouts(opts: PgConnectOptions, timeouts: CorePoolTimeouts) -> PgConnectOptions {
    opts.options([
        ("statement_timeout", pg_ms(timeouts.statement_timeout)),
        ("lock_timeout", pg_ms(timeouts.lock_timeout)),
        (
            "idle_in_transaction_session_timeout",
            pg_ms(timeouts.idle_in_transaction_timeout),
        ),
    ])
}

/// Connects a core [`PgPool`] from `url` with `max_connections` and `timeouts` applied to every
/// connection.
pub async fn connect_core_pool(
    url: &str,
    max_connections: u32,
    timeouts: CorePoolTimeouts,
) -> std::result::Result<PgPool, sqlx::Error> {
    let opts = PgConnectOptions::from_str(url)?;
    connect_core_pool_with(opts, max_connections, timeouts).await
}

/// Connects a core [`PgPool`] from [`PgConnectOptions`] with `max_connections` and `timeouts`.
pub async fn connect_core_pool_with(
    opts: PgConnectOptions,
    max_connections: u32,
    timeouts: CorePoolTimeouts,
) -> std::result::Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(max_connections)
        .connect_with(apply_timeouts(opts, timeouts))
        .await
}

/// Applies transaction-local `statement_timeout` and `lock_timeout` (`is_local = true`) on an
/// open transaction so the settings reset automatically when the transaction ends.
pub async fn set_local_timeouts(
    conn: &mut PgConnection,
    statement_timeout: Duration,
    lock_timeout: Duration,
) -> Result<()> {
    sqlx::query("select set_config('statement_timeout', $1, true), set_config('lock_timeout', $2, true)")
        .bind(pg_ms(statement_timeout))
        .bind(pg_ms(lock_timeout))
        .execute(conn)
        .await?;
    Ok(())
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
    use sqlx::{Connection as _, Row};

    #[test]
    fn pg_ms_clamps_zero_to_one_ms() {
        assert_eq!(pg_ms(Duration::ZERO), "1ms");
        assert_eq!(pg_ms(Duration::from_millis(250)), "250ms");
        assert_eq!(pg_ms(Duration::from_secs(2)), "2000ms");
    }

    /// T-247: every connection of a core pool carries `statement_timeout`, `lock_timeout` and
    /// `idle_in_transaction_session_timeout`, and a slow statement is killed by Postgres.
    #[sqlx::test(migrations = "../../migrations")]
    async fn core_pool_enforces_statement_and_lock_timeouts(
        _opts: PgPoolOptions,
        connect: PgConnectOptions,
    ) {
        let timeouts = CorePoolTimeouts {
            statement_timeout: Duration::from_millis(250),
            lock_timeout: Duration::from_millis(200),
            idle_in_transaction_timeout: Duration::from_millis(5000),
        };
        let pool = connect_core_pool_with(connect.clone(), 2, timeouts)
            .await
            .expect("connect core pool with timeouts");

        // Verify startup GUC values are active on the session.
        let row = sqlx::query(
            "select current_setting('statement_timeout') as st, \
                    current_setting('lock_timeout') as lt, \
                    current_setting('idle_in_transaction_session_timeout') as it",
        )
        .fetch_one(&pool)
        .await
        .expect("read settings");
        assert_eq!(row.get::<String, _>("st"), "250ms");
        assert_eq!(row.get::<String, _>("lt"), "200ms");
        assert_eq!(row.get::<String, _>("it"), "5s");

        // A slow query is killed by statement_timeout (57014).
        let err = sqlx::query("select pg_sleep(5)")
            .execute(&pool)
            .await
            .expect_err("pg_sleep(5) must be killed by statement_timeout");
        assert!(is_timeout_error(&err), "expected statement timeout, got {err}");
        assert_eq!(
            map_public_timeout(Error::Database(err)).to_api().code,
            ErrorCode::StatementTimeout
        );

        // A lock wait is killed by lock_timeout (55P03) while another connection holds a lock.
        let lock_key: i64 = 0x7275_756d_0000_0247;
        let holder_pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(connect)
            .await
            .expect("holder pool");
        let mut holder = holder_pool
            .acquire()
            .await
            .expect("holder conn")
            .detach();
        sqlx::query("select pg_advisory_lock($1)")
            .bind(lock_key)
            .execute(&mut holder)
            .await
            .expect("take advisory lock");

        let lock_err = sqlx::query("select pg_advisory_lock($1)")
            .bind(lock_key)
            .execute(&pool)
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

        let _ = sqlx::query("select pg_advisory_unlock($1)")
            .bind(lock_key)
            .execute(&mut holder)
            .await;
        let _ = holder.close().await;
        holder_pool.close().await;

        // Per-transaction public timeout overrides session default and resets on commit.
        let tenant = TenantId::new();
        let mut tx = begin_tenant_with_timeout(
            &pool,
            tenant,
            Duration::from_millis(120),
            Duration::from_millis(80),
        )
        .await
        .expect("begin tenant with timeout");
        let tx_row = sqlx::query(
            "select current_setting('statement_timeout') as st, \
                    current_setting('lock_timeout') as lt",
        )
        .fetch_one(&mut *tx)
        .await
        .expect("read tx settings");
        assert_eq!(tx_row.get::<String, _>("st"), "120ms");
        assert_eq!(tx_row.get::<String, _>("lt"), "80ms");
        let slow_tx = sqlx::query("select pg_sleep(5)")
            .execute(&mut *tx)
            .await
            .expect_err("slow query inside tx must time out");
        assert!(is_timeout_error(&slow_tx), "got {slow_tx}");
        drop(tx);

        // Connection returned to the pool still has its session default, not the local override.
        let after = sqlx::query(
            "select current_setting('statement_timeout') as st, \
                    current_setting('lock_timeout') as lt",
        )
        .fetch_one(&pool)
        .await
        .expect("read settings after tx");
        assert_eq!(after.get::<String, _>("st"), "250ms");
        assert_eq!(after.get::<String, _>("lt"), "200ms");
        pool.close().await;
    }
}
