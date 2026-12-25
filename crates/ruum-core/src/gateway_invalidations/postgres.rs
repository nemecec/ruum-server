//! Postgres [`GatewayInvalidationStore`] (migration `0094_gateway_invalidations.sql`).
//!
//! Writes call [`record_in`] on the caller's existing database transaction (tenant or system),
//! inserting into `gateway_invalidations` and calling `pg_notify('ruum_gateway_inv', '')`.
//! Postgres delivers the notification only when the transaction commits, coalescing multiple
//! writes in one transaction into a single empty notification.
//!
//! Reads run inside a single `REPEATABLE READ READ ONLY` transaction so
//! `ruum_gateway_invalidations_head()` and `ruum_gateway_invalidations_after(...)` observe the
//! exact same MVCC snapshot.
//!
//! One [`spawn_listener`] task per `ruum-server` process holds at most one dedicated `PgListener`
//! connection (never consuming the serving pool) and fans wakeups out to waiting long-polls via
//! a local `tokio::sync::broadcast::Sender<()>`.

use super::{
    CursorDecode, FeedCursor, FeedPage, GatewayInvalidationStore, InvalidationItem,
    InvalidationKind, MAX_LIMIT, NOTIFY_CHANNEL, NewInvalidation, RETENTION, Snapshot,
    compute_next_cursor, needs_resync, unix_millis,
};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId};
use async_trait::async_trait;
use sqlx::postgres::{PgListener, PgPoolOptions};
use sqlx::{PgConnection, PgPool, Row};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use time::OffsetDateTime;
use tokio::sync::broadcast;
use uuid::Uuid;

/// Inserts one invalidation row into `gateway_invalidations` in the caller's transaction and
/// queues a commit-delivered `NOTIFY ruum_gateway_inv`.
///
/// Row-level security applies: the caller's transaction must have `ruum.tenant_id` set to
/// `inv.tenant_id` or `ruum.system = 'on'`.
pub async fn record_in(conn: &mut PgConnection, inv: &NewInvalidation) -> Result<()> {
    sqlx::query(
        "insert into gateway_invalidations (kind, tenant_id, app_id, target_id, host) \
         values ($1, $2, $3, $4, $5)",
    )
    .bind(inv.kind.as_i16())
    .bind(inv.tenant_id.0)
    .bind(inv.app_id.map(|n| n.0))
    .bind(inv.target_id)
    .bind(inv.host.as_deref())
    .execute(&mut *conn)
    .await?;
    sqlx::query("select pg_notify($1, '')")
        .bind(NOTIFY_CHANNEL)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Postgres-backed [`GatewayInvalidationStore`].
#[derive(Debug)]
pub struct PgGatewayInvalidations {
    pool: PgPool,
    notify: broadcast::Sender<()>,
    retention: Duration,
    resyncs: AtomicU64,
}

impl PgGatewayInvalidations {
    pub fn new(pool: PgPool) -> Self {
        Self::with_retention(pool, RETENTION)
    }

    pub fn with_retention(pool: PgPool, retention: Duration) -> Self {
        let (notify, _) = broadcast::channel(64);
        Self {
            pool,
            notify,
            retention,
            resyncs: AtomicU64::new(0),
        }
    }

    /// Sender fed by [`spawn_listener`] on `LISTEN ruum_gateway_inv`.
    pub fn notifier(&self) -> broadcast::Sender<()> {
        self.notify.clone()
    }
}

/// Runs the single per-server `LISTEN ruum_gateway_inv` connection (at most 1 dedicated Postgres
/// connection per `ruum-server` pod, outside the serving pool) and fans wakeups out to `notify`.
///
/// Reconnects automatically with bounded backoff; waiting long-pollers also use a 500 ms fallback
/// ticker so a dropped notification or transient disconnect never stalls delivery beyond 1 s.
pub fn spawn_listener(pool: PgPool, notify: broadcast::Sender<()>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let options = crate::db_pool::holder_options(&pool);
        let mut backoff = Duration::from_millis(200);
        loop {
            let listener_pool = match PgPoolOptions::new()
                .max_connections(1)
                .max_lifetime(None)
                .idle_timeout(None)
                .acquire_timeout(Duration::from_secs(5))
                .connect_with(options.clone())
                .await
            {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!(
                        target: "ruum::gateway_invalidations",
                        error = %e,
                        "could not connect PgListener for gateway invalidations; retrying"
                    );
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(5));
                    continue;
                }
            };
            let mut listener = match PgListener::connect_with(&listener_pool).await {
                Ok(l) => l,
                Err(e) => {
                    tracing::warn!(
                        target: "ruum::gateway_invalidations",
                        error = %e,
                        "could not start PgListener for gateway invalidations; retrying"
                    );
                    listener_pool.close().await;
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(5));
                    continue;
                }
            };
            if let Err(e) = listener.listen(NOTIFY_CHANNEL).await {
                tracing::warn!(
                    target: "ruum::gateway_invalidations",
                    error = %e,
                    "LISTEN ruum_gateway_inv failed; retrying"
                );
                drop(listener);
                listener_pool.close().await;
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(5));
                continue;
            }
            backoff = Duration::from_millis(200);
            // Wake any waiting long-pollers in case commits happened while disconnected.
            let _ = notify.send(());
            loop {
                match listener.try_recv().await {
                    Ok(Some(_notification)) => {
                        let _ = notify.send(());
                    }
                    Ok(None) => {
                        // Connection dropped and PgListener reconnected: wake waiters to re-query.
                        let _ = notify.send(());
                    }
                    Err(e) => {
                        tracing::warn!(
                            target: "ruum::gateway_invalidations",
                            error = %e,
                            "PgListener for gateway invalidations failed; reconnecting"
                        );
                        break;
                    }
                }
            }
            drop(listener);
            listener_pool.close().await;
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(5));
        }
    })
}

async fn read_head(
    conn: &mut PgConnection,
) -> Result<(Snapshot, Option<u64>, OffsetDateTime)> {
    let row = sqlx::query("select snap, swept_xid, db_now from ruum_gateway_invalidations_head()")
        .fetch_one(conn)
        .await?;
    let snap_s: String = row.try_get("snap")?;
    let snap = Snapshot::parse(&snap_s)
        .ok_or_else(|| Error::Internal("pg_current_snapshot returned an unparseable value".into()))?;
    let swept_s: Option<String> = row.try_get("swept_xid")?;
    let swept = match swept_s {
        Some(s) => Some(
            s.parse::<u64>()
                .map_err(|_| Error::Internal("swept_through_xid is not a u64".into()))?,
        ),
        None => None,
    };
    let db_now: OffsetDateTime = row.try_get("db_now")?;
    Ok((snap, swept, db_now))
}

#[async_trait]
impl GatewayInvalidationStore for PgGatewayInvalidations {
    async fn latest_cursor(&self) -> Result<String> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("set transaction isolation level repeatable read, read only")
            .execute(&mut *tx)
            .await?;
        let (snap, _, db_now) = read_head(&mut tx).await?;
        tx.commit().await?;
        Ok(FeedCursor {
            at_ms: unix_millis(db_now),
            snap,
            partial: None,
        }
        .encode())
    }

    async fn read_after(&self, after_cursor: &str, limit: u32) -> Result<FeedPage> {
        let limit = limit.clamp(1, MAX_LIMIT) as usize;
        let decoded = FeedCursor::decode(after_cursor);
        if matches!(decoded, CursorDecode::Invalid) {
            return Err(Error::Api(ApiError::new(
                ErrorCode::BadRequest,
                "the invalidation feed cursor is not valid",
            )));
        }

        let mut tx = self.pool.begin().await?;
        sqlx::query("set transaction isolation level repeatable read, read only")
            .execute(&mut *tx)
            .await?;
        let (head_snap, swept_xid, db_now) = read_head(&mut tx).await?;
        let latest = FeedCursor {
            at_ms: unix_millis(db_now),
            snap: head_snap.clone(),
            partial: None,
        }
        .encode();

        let prev = match decoded {
            CursorDecode::Valid(c) => c,
            CursorDecode::UnknownVersion => {
                tx.commit().await?;
                self.resyncs.fetch_add(1, Ordering::Relaxed);
                return Ok(FeedPage {
                    cursor: latest,
                    resync: true,
                    has_more: false,
                    items: Vec::new(),
                });
            }
            CursorDecode::Invalid => unreachable!("handled above"),
        };

        if needs_resync(&prev, &head_snap, swept_xid, db_now, self.retention) {
            tx.commit().await?;
            self.resyncs.fetch_add(1, Ordering::Relaxed);
            return Ok(FeedPage {
                cursor: latest,
                resync: true,
                has_more: false,
                items: Vec::new(),
            });
        }

        let snap_str = prev.snap.format();
        let partial_xid = prev.partial.map(|(x, _)| x.to_string());
        let partial_seq = prev.partial.map(|(_, s)| s);
        let rows = sqlx::query(
            "select seq, txid, created_at, kind, tenant_id, app_id, target_id, host \
             from ruum_gateway_invalidations_after($1, $2, $3, $4)",
        )
        .bind(&snap_str)
        .bind(partial_xid.as_deref())
        .bind(partial_seq)
        .bind(i32::try_from(limit + 1).unwrap_or(513))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;

        let mut parsed: Vec<(u64, InvalidationItem)> = Vec::with_capacity(rows.len());
        for row in &rows {
            let seq: i64 = row.try_get("seq")?;
            let txid_s: String = row.try_get("txid")?;
            let txid: u64 = txid_s
                .parse()
                .map_err(|_| Error::Internal("gateway_invalidations.txid is not a u64".into()))?;
            let kind_i: i16 = row.try_get("kind")?;
            let kind = InvalidationKind::from_i16(kind_i)
                .map(|k| k.as_str().to_owned())
                .unwrap_or_else(|| format!("unknown_{kind_i}"));
            let tenant_id = TenantId(row.try_get::<Uuid, _>("tenant_id")?);
            let app_id = row.try_get::<Option<Uuid>, _>("app_id")?.map(NodeId);
            let target_id: Option<Uuid> = row.try_get("target_id")?;
            let host: Option<String> = row.try_get("host")?;
            parsed.push((
                txid,
                InvalidationItem {
                    seq,
                    kind,
                    tenant_id,
                    app_id,
                    target_id,
                    host,
                },
            ));
        }

        let has_more = parsed.len() > limit;
        let next_row = if has_more {
            let (txid, item) = parsed.pop().expect("len > limit");
            Some((txid, item.seq))
        } else {
            None
        };
        let page_keys: Vec<(u64, i64)> = parsed.iter().map(|(x, i)| (*x, i.seq)).collect();
        let next_cursor = compute_next_cursor(&head_snap, db_now, &prev, &page_keys, next_row);
        let items: Vec<InvalidationItem> = parsed.into_iter().map(|(_, i)| i).collect();
        Ok(FeedPage {
            cursor: next_cursor.encode(),
            resync: false,
            has_more,
            items,
        })
    }

    fn subscribe(&self) -> broadcast::Receiver<()> {
        self.notify.subscribe()
    }

    async fn sweep(&self, cutoff: OffsetDateTime, batch: u32) -> Result<u64> {
        let deleted: i64 =
            sqlx::query_scalar("select ruum_gateway_invalidations_sweep($1, $2)")
                .bind(cutoff)
                .bind(i32::try_from(batch.clamp(1, 5000)).unwrap_or(500))
                .fetch_one(&self.pool)
                .await?;
        Ok(u64::try_from(deleted.max(0)).unwrap_or(0))
    }

    fn resync_count(&self) -> u64 {
        self.resyncs.load(Ordering::Relaxed)
    }
}
