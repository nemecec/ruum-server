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
    /// Shreds one person's raw copies in `tenant` and marks the person in **every app of the
    /// tenant** (trashed apps included), so a later batch of a visit issued before the erasure
    /// gets no new key, also in an app where the person had no key yet (card G-4, backlog
    /// T-183, Kimi finding on O-3b). The pairwise subjects of one person differ between apps:
    /// the job recomputes the gateway subject for each app. Apps come from the app directory in
    /// pages of [`APPS_PER_PAGE`]; apps that still hold keys but are no longer in the directory
    /// (none in PostgreSQL: the keys cascade with the app row) are shredded too.
    pub async fn shred_person(&self, tenant: TenantId, user: UserId) -> Result<u64> {
        // Without a pseudonym key the space never made a pairwise subject: no raw copy names a
        // person, and no visit that was issued before can bring one. The erasure makes no key.
        let Some(root) = self.keys.existing_tenant_key(tenant).await? else {
            return Ok(0);
        };
        let mut count = 0;
        if let Some(directory) = &self.apps {
            let mut after = None;
            loop {
                let page = directory.list_app_ids(tenant, after, APPS_PER_PAGE).await?;
                for app in &page {
                    let subject = pairwise(root.as_bytes(), *app, user.0);
                    count += self.shred_end_user(tenant, *app, &subject).await?;
                }
                if page.len() < APPS_PER_PAGE as usize {
                    break;
                }
                after = page.last().copied();
            }
        }
        let mut apps = self.days.apps(tenant, None).await?;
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

/// Apps per page of the app directory in [`RawCopies::shred_person`].
pub const APPS_PER_PAGE: u32 = 64;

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

/// The most target tenants that one call of [`process_jobs`] shreds for account
/// jobs. A target with no raw-copy keys costs one short tenant transaction.
pub const TARGETS_PER_STEP: usize = 256;

/// The most home tenants with an unfinished account job that one tick of
/// [`run`] continues, before the tick goes on with the directory walk.
const PENDING_HOMES_PER_TICK: usize = 8;

/// Process up to sixteen jobs in a tenant. A member job shreds the home tenant.
/// An account job walks the tenant ID directory from its cursor and shreds one
/// target tenant per transaction. It checkpoints the cursor after each target,
/// so a crash replays at most one tenant. All account jobs of the call share a
/// budget of [`TARGETS_PER_STEP`] targets.
///
/// A job that fails is logged and stays in the table. The other jobs go on.
/// Returns `true` when an account job is not finished, so the caller can come
/// back to this home tenant at once (see [`run`]).
pub async fn process_jobs(pool: &PgPool, copies: &RawCopies, home: TenantId) -> Result<bool> {
    process_jobs_within(pool, copies, home, TARGETS_PER_STEP).await
}

/// [`process_jobs`] with a given target budget (tests use a small one).
pub(crate) async fn process_jobs_within(
    pool: &PgPool,
    copies: &RawCopies,
    home: TenantId,
    mut budget: usize,
) -> Result<bool> {
    let mut tx = begin_tenant(pool, home).await?;
    let jobs: Vec<(UserId, bool, Option<TenantId>, i64)> = sqlx::query_as(
        "select user_id, all_tenants, after_tenant, generation from telemetry_erasure_jobs
         where tenant_id=$1 order by user_id, all_tenants limit 16",
    )
    .bind(home)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut pending = false;
    for (user, all, cursor, generation) in jobs {
        let job = Job {
            home,
            user,
            all,
            generation,
        };
        let done = if all {
            job.walk(pool, copies, cursor, &mut budget).await
        } else {
            job.member(pool, copies).await.map(|()| true)
        };
        match done {
            Ok(true) => {}
            Ok(false) => pending |= all,
            Err(error) => {
                pending |= all;
                tracing::warn!(%home, all_tenants = all, error = %crate::providers::store::error_text(&error), "Telemetry erasure job failed; it will retry");
            }
        }
    }
    Ok(pending)
}

/// One row of `telemetry_erasure_jobs`. `generation` changes when the trigger
/// enqueues the same job again, so a stale step never deletes or moves it.
struct Job {
    home: TenantId,
    user: UserId,
    all: bool,
    generation: i64,
}

impl Job {
    async fn member(&self, pool: &PgPool, copies: &RawCopies) -> Result<()> {
        copies.shred_person(self.home, self.user).await?;
        self.finish(pool, None).await?;
        Ok(())
    }

    /// Returns `Ok(true)` when the walk reached the end of the directory and the
    /// job is gone, `Ok(false)` when the budget ran out or the job changed.
    async fn walk(
        &self,
        pool: &PgPool,
        copies: &RawCopies,
        mut cursor: Option<TenantId>,
        budget: &mut usize,
    ) -> Result<bool> {
        while *budget > 0 {
            let Some(target) = next_tenant(pool, cursor).await? else {
                self.finish(pool, cursor).await?;
                return Ok(true);
            };
            *budget -= 1;
            copies.shred_person(target, self.user).await?;
            let mut tx = begin_tenant(pool, self.home).await?;
            let moved = sqlx::query(
                "update telemetry_erasure_jobs set after_tenant=$6 where tenant_id=$1
                 and user_id=$2 and all_tenants=$3 and after_tenant is not distinct from $4
                 and generation=$5",
            )
            .bind(self.home)
            .bind(self.user)
            .bind(self.all)
            .bind(cursor)
            .bind(self.generation)
            .bind(target)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            tx.commit().await?;
            if moved == 0 {
                // Enqueued again (or gone): the next call starts from the new row.
                return Ok(false);
            }
            cursor = Some(target);
        }
        Ok(false)
    }

    async fn finish(&self, pool: &PgPool, cursor: Option<TenantId>) -> Result<()> {
        let mut tx = begin_tenant(pool, self.home).await?;
        sqlx::query(
            "delete from telemetry_erasure_jobs where tenant_id=$1 and user_id=$2
             and all_tenants=$3 and after_tenant is not distinct from $4 and generation=$5",
        )
        .bind(self.home)
        .bind(self.user)
        .bind(self.all)
        .bind(cursor)
        .bind(self.generation)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

/// The erasure and retention worker. Each 5-second tick does two things:
///
/// 1. It continues the account jobs of up to [`PENDING_HOMES_PER_TICK`] home
///    tenants that an earlier call left unfinished, each by up to
///    [`TARGETS_PER_STEP`] target tenants.
/// 2. It walks the next 32 tenants of the directory. For each it runs the
///    tenant's jobs, the retention sweep of the raw copies' keys, and once a day the
///    retention of the log records ([`super::retention`]).
///
/// Bound for an account deletion with N tenants: the walk finds the job within
/// one walk cycle (ceil(N / 32) ticks, about 13 minutes at 5,000 tenants).
/// After that, the job advances by [`TARGETS_PER_STEP`] tenants every tick, so
/// the full pass over the directory takes ceil(N / 256) more ticks (about 100
/// seconds at 5,000 tenants), while fewer than eight home tenants have account
/// jobs open. A restart forgets the pending list; the walk finds the jobs again
/// from their durable cursors. Member jobs finish when the walk reaches the
/// home tenant.
pub async fn run(
    pool: Option<PgPool>,
    tenants: Arc<dyn crate::tenants::TenantStore>,
    copies: Arc<RawCopies>,
    logs: super::retention::LogRetention,
) {
    let mut after = None;
    let mut pending: std::collections::VecDeque<TenantId> = Default::default();
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Some(pool) = &pool {
            for _ in 0..pending.len().min(PENDING_HOMES_PER_TICK) {
                let Some(home) = pending.pop_front() else {
                    break;
                };
                match process_jobs(pool, &copies, home).await {
                    Ok(false) => {}
                    Ok(true) => pending.push_back(home),
                    Err(_) => {
                        tracing::warn!(%home, "Telemetry erasure job will retry");
                        pending.push_back(home);
                    }
                }
            }
        }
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
                && !pending.contains(&tenant)
            {
                match process_jobs(pool, &copies, tenant).await {
                    Ok(false) => {}
                    Ok(true) => pending.push_back(tenant),
                    Err(_) => tracing::warn!(%tenant, "Telemetry erasure job will retry"),
                }
            }
            if copies.sweep(tenant).await.is_err() {
                tracing::warn!(%tenant, "Telemetry key sweep will retry");
            }
            let swept = match tenants.find(tenant).await {
                Ok(t) => logs.sweep(tenant, t.plan, crate::now()).await.map(|_| ()),
                Err(e) => Err(e),
            };
            if let Err(e) = swept {
                tracing::warn!(%tenant, error = %e, "App log retention will retry");
            }
        }
    }
}
