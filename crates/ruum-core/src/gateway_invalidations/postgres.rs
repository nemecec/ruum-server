//! The rows of the feed in Postgres (migration `0098_gateway_invalidations.sql`).

use super::{
    Found, GatewayInvalidationStore, InvalidationItem, InvalidationKind, Look, MAX_ITEMS, MAX_SCAN,
    NewInvalidation, Place, Snapshot,
};
use crate::error::{Error, Result};
use crate::ids::{NodeId, TenantId};
use async_trait::async_trait;
use serde::Deserialize;
use sqlx::{PgConnection, PgPool};
use std::time::Duration;
use uuid::Uuid;

/// Writes a row in the caller's transaction, once for each transaction. The transaction works for
/// the workspace of the row or for the system.
pub async fn record_in(conn: &mut PgConnection, inv: &NewInvalidation) -> Result<()> {
    record_about(conn, inv, &[]).await
}

/// The row of a change of rights that the checks see from now on, about `nodes` (none named: any).
/// It does not ask whether the workspace has an app: the worker of the outbox reads in the snapshot
/// of its beginning, and the first app of the workspace can be younger.
pub(crate) async fn record_applied_rights(
    conn: &mut PgConnection,
    tenant: TenantId,
    nodes: &[Uuid],
) -> Result<()> {
    sqlx::query(
        "insert into gateway_invalidations (tenant_id, kind) select $1, $2 \
         where cardinality($3::uuid[]) = 0 or exists ( \
             select 1 from unnest($3::uuid[]) c (id) \
             left join nodes n on n.tenant_id = $1 and n.id = c.id \
             where n.id is null or n.kind not in ('file', 'link')) \
         on conflict do nothing",
    )
    .bind(tenant.0)
    .bind(InvalidationKind::TenantAccessChanged.as_i16())
    .bind(nodes)
    .execute(conn)
    .await?;
    Ok(())
}

/// [`record_in`] for a change of `nodes`. The kinds that name a whole workspace make a row only
/// when the workspace has an app and one of the nodes can be an app or have one below it (none
/// named: any).
pub(crate) async fn record_about(
    conn: &mut PgConnection,
    inv: &NewInvalidation,
    nodes: &[Uuid],
) -> Result<()> {
    let q = if inv.kind.needs_an_app() {
        sqlx::query(
            "insert into gateway_invalidations (tenant_id, kind, app_id, target_id, host) \
             select $1, $2, $3, $4, $5 \
             where exists (select 1 from apps where tenant_id = $1) \
               and (cardinality($6::uuid[]) = 0 or exists ( \
                 select 1 from unnest($6::uuid[]) c (id) \
                 left join nodes n on n.tenant_id = $1 and n.id = c.id \
                 where n.id is null or n.kind not in ('file', 'link'))) \
             on conflict do nothing",
        )
    } else {
        sqlx::query(
            "insert into gateway_invalidations (tenant_id, kind, app_id, target_id, host) \
             values ($1, $2, $3, $4, $5) on conflict do nothing",
        )
    };
    let q = q
        .bind(inv.tenant_id.0)
        .bind(inv.kind.as_i16())
        .bind(inv.app_id.map(|n| n.0))
        .bind(inv.target_id)
        .bind(inv.host.as_deref());
    let q = if inv.kind.needs_an_app() {
        q.bind(nodes)
    } else {
        q
    };
    q.execute(conn).await?;
    Ok(())
}

/// The most sign-ins to apps that the end of one platform session names.
pub(crate) const MAX_SIGN_OUT_ROWS: i64 = 10_000;

/// Names every live sign-in to an app that ends with the platform session `platform`. One statement
/// with a limit: the caller holds the lock of the session, and a sign-out must not fail because a
/// person signed in to apps very often. What is over the limit ends with the time limits of the
/// gateways.
pub(crate) async fn record_sign_out(conn: &mut PgConnection, platform: Uuid) -> Result<()> {
    sqlx::query(
        "insert into gateway_invalidations (tenant_id, kind, app_id, target_id) \
         select tenant_id, $2, app_node_id, id from app_sessions \
         where platform_session_id = $1 and ended_at is null and expires_at > now() \
         limit $3 on conflict do nothing",
    )
    .bind(platform)
    .bind(InvalidationKind::AppSessionEnded.as_i16())
    .bind(MAX_SIGN_OUT_ROWS)
    .execute(conn)
    .await?;
    Ok(())
}

/// The custom domains of a workspace whose apps may be back from the trash. A gateway keeps "no such
/// domain" and "nobody can activate it" by the host only, so no other row reaches these. An app has
/// at most [`crate::apps::domains::MAX_DOMAINS_PER_APP`], and only the restore of a folder or of an
/// app writes them.
pub(crate) async fn record_domains(
    conn: &mut PgConnection,
    tenant: TenantId,
    node: Option<NodeId>,
) -> Result<()> {
    sqlx::query(
        "insert into gateway_invalidations (tenant_id, kind, app_id, host) \
         select tenant_id, $2, app_node_id, host from app_domains \
         where tenant_id = $1 and state in ('active', 'pending_certificate') \
           and not exists (select 1 from nodes n where n.tenant_id = $1 and n.id = $3 \
                           and n.kind in ('file', 'link')) \
         on conflict do nothing",
    )
    .bind(tenant.0)
    .bind(InvalidationKind::DomainChanged.as_i16())
    .bind(node.map(|n| n.0))
    .execute(conn)
    .await?;
    Ok(())
}

pub struct PgGatewayInvalidations {
    pool: PgPool,
    max_items: usize,
    max_scan: usize,
}

impl PgGatewayInvalidations {
    pub fn new(pool: PgPool) -> Self {
        Self::with_limits(pool, MAX_ITEMS, MAX_SCAN)
    }

    pub(crate) fn with_limits(pool: PgPool, max_items: usize, max_scan: usize) -> Self {
        Self {
            pool,
            max_items,
            max_scan,
        }
    }
}

#[derive(Deserialize)]
struct Row {
    kind: i16,
    tenant_id: TenantId,
    app_id: Option<NodeId>,
    target_id: Option<Uuid>,
    host: Option<String>,
    tenant_slug: Option<String>,
}

fn rows<T: serde::de::DeserializeOwned>(items: serde_json::Value) -> Result<Vec<T>> {
    serde_json::from_value(items).map_err(|e| Error::Internal(format!("gateway feed: {e}")))
}

fn snapshot(raw: &str) -> Result<Snapshot> {
    Snapshot::parse(raw).ok_or_else(|| Error::Internal("gateway feed: a bad snapshot".into()))
}

#[async_trait]
impl GatewayInvalidationStore for PgGatewayInvalidations {
    async fn look(&self, after: Option<&Snapshot>) -> Result<Look> {
        type Read = (String, String, Option<String>, i32, serde_json::Value);
        // The origin: a database that is restored runs in a server that started later, also when it
        // is restored in place, and a promoted standby is another server.
        let (origin, now, swept, how, items): Read = sqlx::query_as(
            "select (extract(epoch from pg_postmaster_start_time()) * 1000000)::bigint::text \
                        || '-' || (select oid::text from pg_database \
                                   where datname = current_database()), \
                        snap, swept_snap, how, items \
                 from ruum_gateway_invalidations_read($1::text::pg_snapshot, $2, $3)",
        )
        .bind(after.map(Snapshot::format))
        .bind(self.max_items as i32)
        .bind(self.max_scan as i32)
        .fetch_one(&self.pool)
        .await?;
        let found = match how {
            0 => Found::Items(
                rows::<Row>(items)?
                    .into_iter()
                    .map(|r| InvalidationItem {
                        // A row of a newer release: the gateway drops the whole workspace.
                        kind: InvalidationKind::from_i16(r.kind)
                            .map_or_else(|| format!("kind_{}", r.kind), |k| k.as_str().to_owned()),
                        tenant_id: r.tenant_id,
                        app_id: r.app_id,
                        target_id: r.target_id,
                        host: r.host,
                        tenant_slug: r.tenant_slug,
                    })
                    .collect(),
            ),
            1 => Found::Names(rows(items)?),
            _ => Found::TooMany,
        };
        Ok(Look {
            now: Place {
                origin,
                seen: snapshot(&now)?,
            },
            swept: swept.as_deref().map(snapshot).transpose()?,
            found,
        })
    }

    async fn sweep(&self, age: Duration, batch: u32) -> Result<u32> {
        let gone: i32 = sqlx::query_scalar("select ruum_gateway_invalidations_sweep($1, $2)")
            .bind(i32::try_from(age.as_millis()).unwrap_or(i32::MAX))
            .bind(batch.clamp(1, 5000) as i32)
            .fetch_one(&self.pool)
            .await?;
        Ok(gone.unsigned_abs())
    }
}
