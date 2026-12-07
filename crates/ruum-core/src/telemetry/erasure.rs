//! Platform erasure jobs. Only the tenant ID directory needs system lookup.
//! Each key lookup, deletion and job checkpoint runs in one tenant.
use super::raw_copy::RawCopies;
use crate::identity::app_sign_in::pairwise;
use crate::ids::{TenantId, UserId};
use crate::journal::postgres::begin_tenant;
use crate::{Context, Result};
use async_trait::async_trait;
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;

impl RawCopies {
    /// The pairwise subjects of one person differ between apps. Recompute the
    /// gateway subject for each app with keys, including apps in the trash.
    pub async fn shred_person(&self, tenant: TenantId, user: UserId) -> Result<u64> {
        let mut apps = self.days.apps(tenant, None).await?;
        if apps.is_empty() {
            return Ok(0);
        }
        let root = self.keys.tenant_key(tenant).await?;
        let mut count = 0;
        while let Some(last) = apps.last().copied() {
            for app in apps {
                let subject = pairwise(root.as_bytes(), app, user.0);
                count += self.shred_end_user(tenant, app, &subject).await?;
            }
            apps = self.days.apps(tenant, Some(last)).await?;
        }
        Ok(count)
    }
}

#[async_trait]
impl crate::tenants::MemberCleanup for RawCopies {
    async fn member_removed(&self, ctx: &Context, user: UserId) -> Result<()> {
        self.shred_person(ctx.tenant, user).await?;
        Ok(())
    }
}

/// The global router returns just the next tenant ID in a system transaction.
async fn next_tenant(pool: &PgPool, after: Option<TenantId>) -> Result<Option<TenantId>> {
    let mut tx = pool.begin().await?;
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await?;
    let id = sqlx::query_scalar(
        "select id from tenants where ($1::uuid is null or id>$1) order by id limit 1",
    )
    .bind(after)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// Process up to sixteen jobs in a tenant. For an account deletion, advance by
/// one target tenant. A crash before checkpoint replays that tenant.
pub async fn process_jobs(pool: &PgPool, copies: &RawCopies, home: TenantId) -> Result<()> {
    let mut tx = begin_tenant(pool, home).await?;
    let jobs: Vec<(UserId, bool, Option<TenantId>, i64)> = sqlx::query_as(
        "select user_id, all_tenants, after_tenant, generation from telemetry_erasure_jobs
         where tenant_id=$1 order by user_id, all_tenants limit 16",
    )
    .bind(home)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    for (user, all, cursor, generation) in jobs {
        let next = if all {
            next_tenant(pool, cursor).await?
        } else {
            Some(home)
        };
        if let Some(target) = next {
            copies.shred_person(target, user).await?;
        }
        let mut tx = begin_tenant(pool, home).await?;
        if all && next.is_some() {
            sqlx::query("update telemetry_erasure_jobs set after_tenant=$6 where tenant_id=$1
                and user_id=$2 and all_tenants=$3 and after_tenant is not distinct from $4 and generation=$5")
                .bind(home).bind(user).bind(all).bind(cursor).bind(generation)
                .bind(next).execute(&mut *tx).await?;
        } else {
            sqlx::query(
                "delete from telemetry_erasure_jobs where tenant_id=$1 and user_id=$2
                and all_tenants=$3 and after_tenant is not distinct from $4 and generation=$5",
            )
            .bind(home)
            .bind(user)
            .bind(all)
            .bind(cursor)
            .bind(generation)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
    }
    Ok(())
}

pub async fn run(
    pool: Option<PgPool>,
    tenants: Arc<dyn crate::tenants::TenantStore>,
    copies: Arc<RawCopies>,
) {
    let mut after = None;
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        for _ in 0..32 {
            let next = match &pool {
                Some(pool) => next_tenant(pool, after).await,
                None => tenants
                    .list_all(after, 1)
                    .await
                    .map(|p| p.first().map(|t| t.id)),
            };
            let tenant = match next {
                Ok(Some(t)) => t,
                Ok(None) => {
                    after = None;
                    break;
                }
                Err(_) => {
                    tracing::warn!("Could not read the tenant directory for telemetry erasure");
                    break;
                }
            };
            after = Some(tenant);
            if let Some(pool) = &pool
                && process_jobs(pool, &copies, tenant).await.is_err()
            {
                tracing::warn!(%tenant, "Telemetry erasure job will retry");
            }
            if copies.sweep(tenant).await.is_err() {
                tracing::warn!(%tenant, "Telemetry key sweep will retry");
            }
        }
    }
}
