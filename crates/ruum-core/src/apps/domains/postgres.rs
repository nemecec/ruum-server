//! The Postgres [`DomainStore`]: table `app_domains` (migrations 0011 and 0038).
//!
//! Every tenant query filters by `tenant_id` and runs in a tenant transaction (forced row-level
//! security). Only the narrow cross-tenant checks (`tls_ask_known`, `activate_pending`,
//! `expire_pending`, `due_for_verification`, the `PendingVerified` branch of `record_check`, and
//! the 1-bit active-host conflict check before insert) run as the system. `activate_pending`,
//! `expire_pending` and `PendingVerified` also write: other tenants' rows of one host (fail or
//! move back to `pending_dns`) or one due batch, returning nothing of those rows.

use super::*;
use crate::actor::{PrincipalKind, PrincipalRef};
use crate::ids::{PrincipalId, UserId};
use crate::journal::postgres::{append, begin_tenant};
use crate::journal::{EventType, NewEntry};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

/// The Postgres store of custom domains.
#[derive(Clone, Debug)]
pub struct PgDomainStore {
    pool: sqlx::PgPool,
}

impl PgDomainStore {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self { pool }
    }
}

const COLUMNS: &str = "tenant_id, id, app_node_id, host, state::text as state, txt_token_hash, \
    txt_token, error, certificate_expires_at, pending_expires_at, last_checked_at, \
    txt_missing_since, activated_at, last_attempt_at, created_kind, created_by, created_obo, \
    created_at";

fn domain_row(r: &PgRow) -> Result<DomainRow> {
    let state_str: String = r.try_get("state")?;
    let state = DomainState::parse(&state_str)
        .ok_or_else(|| Error::Internal(format!("unknown domain state {state_str}")))?;
    let hash_vec: Vec<u8> = r.try_get("txt_token_hash")?;
    let txt_token_hash: [u8; 32] = hash_vec
        .try_into()
        .map_err(|_| Error::Internal("txt_token_hash is not 32 bytes".into()))?;
    let created_kind: PrincipalKind = r.try_get("created_kind")?;
    let created_by: Uuid = r.try_get("created_by")?;
    let created_obo: Option<Uuid> = r.try_get("created_obo")?;
    Ok(DomainRow {
        tenant_id: r.try_get("tenant_id")?,
        id: r.try_get("id")?,
        app_node_id: r.try_get("app_node_id")?,
        host: r.try_get("host")?,
        state,
        txt_token_hash,
        txt_token: r.try_get("txt_token")?,
        error: r.try_get("error")?,
        certificate_expires_at: r.try_get("certificate_expires_at")?,
        pending_expires_at: r.try_get("pending_expires_at")?,
        last_checked_at: r.try_get("last_checked_at")?,
        txt_missing_since: r.try_get("txt_missing_since")?,
        activated_at: r.try_get("activated_at")?,
        last_attempt_at: r.try_get("last_attempt_at")?,
        created_by: Actor {
            actor: PrincipalRef {
                kind: created_kind,
                id: PrincipalId(created_by),
            },
            on_behalf_of: created_obo.map(UserId),
        },
        created_at: r.try_get("created_at")?,
    })
}

fn is_unique_violation(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.code().as_deref() == Some("23505"))
}

fn unique_constraint_name(e: &sqlx::Error) -> Option<&str> {
    match e {
        sqlx::Error::Database(d) if d.code().as_deref() == Some("23505") => d.constraint(),
        _ => None,
    }
}

async fn begin_system(pool: &sqlx::PgPool) -> Result<sqlx::Transaction<'static, sqlx::Postgres>> {
    let mut tx = pool.begin().await?;
    sqlx::query("select set_config('ruum.system', 'on', true)")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

/// Serializes the verification, re-check and activation of one host (Kimi re-check of W-5): a
/// transaction lock on a hash of the host, so an older proof can never commit over a newer one
/// and an activation never skips the newest proof.
async fn lock_host(tx: &mut sqlx::PgConnection, host: &str) -> Result<()> {
    sqlx::query("select pg_advisory_xact_lock(hashtext('app_domain_host'), hashtext($1))")
        .bind(host)
        .execute(tx)
        .await?;
    Ok(())
}

/// Moves an `active` row back to `pending_dns` with a fresh pending window, unless the row has a
/// newer check (the caller holds the host lock).
async fn revoke_active(
    tx: &mut sqlx::PgConnection,
    tenant: TenantId,
    id: Uuid,
    now: OffsetDateTime,
    pending_expires_at: OffsetDateTime,
    error: &str,
) -> Result<()> {
    let row: Option<(NodeId, String)> = sqlx::query_as(
        "update app_domains \
         set state = 'pending_dns'::app_domain_state, \
             pending_expires_at = $4, \
             txt_missing_since = null, \
             last_checked_at = $3, \
             error = $5 \
         where tenant_id = $1 and id = $2 and state = 'active' \
           and (last_checked_at is null or last_checked_at <= $3) \
         returning app_node_id, host",
    )
    .bind(tenant)
    .bind(id)
    .bind(now)
    .bind(pending_expires_at)
    .bind(error)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((app, host)) = row {
        crate::gateway_invalidations::postgres::record_in(
            &mut *tx,
            &crate::gateway_invalidations::NewInvalidation::domain_changed(
                tenant,
                Some(app),
                Some(&host),
            ),
        )
        .await?;
    }
    Ok(())
}

#[async_trait]
impl DomainStore for PgDomainStore {
    async fn list_for_app(&self, tenant: TenantId, app: NodeId) -> Result<Vec<DomainRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {COLUMNS} from app_domains \
             where tenant_id = $1 and app_node_id = $2 \
             order by created_at, id"
        )))
        .bind(tenant)
        .bind(app)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(domain_row).collect()
    }

    async fn get(&self, tenant: TenantId, app: NodeId, id: Uuid) -> Result<Option<DomainRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {COLUMNS} from app_domains \
             where tenant_id = $1 and app_node_id = $2 and id = $3"
        )))
        .bind(tenant)
        .bind(app)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.as_ref().map(domain_row).transpose()
    }

    async fn insert(&self, ctx: &Context, domain: NewDomain) -> Result<InsertOutcome> {
        // 1-bit cross-tenant check: is this host already active in any tenant? Never names which.
        {
            let mut stx = begin_system(&self.pool).await?;
            let active: bool = sqlx::query_scalar(
                "select exists (select 1 from app_domains where host = $1 and state = 'active')",
            )
            .bind(&domain.host)
            .fetch_one(&mut *stx)
            .await?;
            stx.commit().await?;
            if active {
                return Ok(InsertOutcome::ConflictActive);
            }
        }

        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        // The per-app limit: adds of one app wait for each other, then count in this unit (Kimi
        // review 2 of W-5).
        sqlx::query("select pg_advisory_xact_lock(hashtext('app_domain_app'), hashtext($1::text))")
            .bind(domain.app_node_id)
            .execute(&mut *tx)
            .await?;
        let count: i64 = sqlx::query_scalar(
            "select count(*) from app_domains where tenant_id = $1 and app_node_id = $2",
        )
        .bind(ctx.tenant)
        .bind(domain.app_node_id)
        .fetch_one(&mut *tx)
        .await?;
        if count >= MAX_DOMAINS_PER_APP as i64 {
            tx.rollback().await?;
            return Ok(InsertOutcome::QuotaExceeded);
        }
        let inserted = sqlx::query(sqlx::AssertSqlSafe(format!(
            "insert into app_domains (tenant_id, id, app_node_id, host, state, txt_token_hash, \
                txt_token, pending_expires_at, created_kind, created_by, created_obo, created_at) \
             values ($1, $2, $3, $4, 'pending_dns'::app_domain_state, $5, $6, $7, $8, $9, $10, $11) \
             returning {COLUMNS}"
        )))
        .bind(ctx.tenant)
        .bind(domain.id)
        .bind(domain.app_node_id)
        .bind(&domain.host)
        .bind(domain.txt_token_hash.as_slice())
        .bind(&domain.txt_token)
        .bind(domain.pending_expires_at)
        .bind(ctx.actor.actor.kind)
        .bind(ctx.actor.actor.id.0)
        .bind(ctx.actor.on_behalf_of.map(|u| u.0))
        .bind(domain.created_at)
        .fetch_one(&mut *tx)
        .await;

        let row = match inserted {
            Ok(r) => domain_row(&r)?,
            Err(e) if is_unique_violation(&e) => {
                tx.rollback().await?;
                if unique_constraint_name(&e) == Some("app_domains_host_idx") {
                    return Ok(InsertOutcome::ConflictActive);
                }
                return Ok(InsertOutcome::ConflictTenantHost);
            }
            Err(e) => return Err(e.into()),
        };

        append(
            &mut tx,
            ctx,
            NewEntry {
                node_id: Some(domain.app_node_id),
                revision: None,
                event: EventType::AppDomainAdded,
                data: serde_json::json!({
                    "domain_id": row.id,
                    "host": row.host,
                }),
            },
        )
        .await?;
        tx.commit().await?;
        Ok(InsertOutcome::Inserted(row))
    }

    async fn remove(&self, ctx: &Context, app: NodeId, id: Uuid) -> Result<Option<DomainRow>> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        let deleted = sqlx::query(sqlx::AssertSqlSafe(format!(
            "delete from app_domains \
             where tenant_id = $1 and app_node_id = $2 and id = $3 \
             returning {COLUMNS}"
        )))
        .bind(ctx.tenant)
        .bind(app)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(r) = deleted else {
            tx.rollback().await?;
            return Ok(None);
        };
        let row = domain_row(&r)?;
        append(
            &mut tx,
            ctx,
            NewEntry {
                node_id: Some(app),
                revision: None,
                event: EventType::AppDomainRemoved,
                data: serde_json::json!({
                    "domain_id": row.id,
                    "host": row.host,
                }),
            },
        )
        .await?;
        tx.commit().await?;
        Ok(Some(row))
    }

    async fn remove_app(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let hosts: Vec<String> = sqlx::query_scalar(
            "delete from app_domains where tenant_id = $1 and app_node_id = $2 returning host",
        )
        .bind(tenant)
        .bind(app)
        .fetch_all(&mut *tx)
        .await?;
        for host in hosts {
            crate::gateway_invalidations::postgres::record_in(
                &mut tx,
                &crate::gateway_invalidations::NewInvalidation::domain_changed(
                    tenant,
                    Some(app),
                    Some(&host),
                ),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn is_active_for_app(
        &self,
        tenant: TenantId,
        app: NodeId,
        host: &str,
        now: OffsetDateTime,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // The last attempt got an answer, and that answer is fresh enough (T-196).
        let active: bool = sqlx::query_scalar(
            "select exists (select 1 from app_domains d \
             join nodes n on n.tenant_id = d.tenant_id and n.id = d.app_node_id \
                 and n.trashed_at is null \
             where d.tenant_id = $1 and d.app_node_id = $2 and d.host = $3 \
                 and d.state = 'active' and d.txt_missing_since is null \
                 and d.last_checked_at >= $4 \
                 and (d.last_attempt_at is null or d.last_attempt_at <= d.last_checked_at))",
        )
        .bind(tenant)
        .bind(app)
        .bind(host)
        .bind(now - time::Duration::hours(SIGN_IN_PROOF_MAX_HOURS))
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(active)
    }

    async fn tls_ask_known(&self, host: &str) -> Result<bool> {
        let mut tx = begin_system(&self.pool).await?;
        let known: bool = sqlx::query_scalar(
            "select exists (select 1 from app_domains d \
             join apps a on a.tenant_id = d.tenant_id and a.node_id = d.app_node_id \
             join nodes n on n.tenant_id = a.tenant_id and n.id = a.node_id \
                 and n.trashed_at is null \
             where d.host = $1 \
                 and d.state in ('pending_certificate', 'active') \
                 and (d.pending_expires_at is null or d.pending_expires_at > now()) \
                 and (d.state <> 'pending_certificate' \
                     or (d.last_checked_at >= $2 \
                         and (d.last_attempt_at is null \
                             or d.last_attempt_at <= d.last_checked_at))))",
        )
        .bind(host)
        .bind(crate::now() - time::Duration::seconds(PROOF_FRESH_SECONDS))
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(known)
    }

    async fn activate_pending(
        &self,
        host: &str,
        now: OffsetDateTime,
    ) -> Result<Option<Activation>> {
        let mut tx = begin_system(&self.pool).await?;
        lock_host(&mut tx, host).await?;
        let candidate: Option<(TenantId, Uuid, NodeId, bool)> = sqlx::query_as(
            "select d.tenant_id, d.id, d.app_node_id, d.activated_at is null \
             from app_domains d \
             join apps a on a.tenant_id = d.tenant_id and a.node_id = d.app_node_id \
             join nodes n on n.tenant_id = a.tenant_id and n.id = a.node_id \
                 and n.trashed_at is null \
             where d.host = $1 and d.state = 'pending_certificate' \
                 and d.pending_expires_at > $2 \
                 and d.last_checked_at >= $3 \
                 and (d.last_attempt_at is null or d.last_attempt_at <= d.last_checked_at) \
             order by d.last_checked_at desc, d.id desc \
             limit 1 \
             for update of d",
        )
        .bind(host)
        .bind(now)
        .bind(now - time::Duration::seconds(PROOF_FRESH_SECONDS))
        .fetch_optional(&mut *tx)
        .await?;
        let Some((tenant, id, app, first)) = candidate else {
            tx.rollback().await?;
            return Ok(None);
        };
        let res = sqlx::query(
            "update app_domains \
             set state = 'active'::app_domain_state, \
                 pending_expires_at = null, \
                 activated_at = coalesce(activated_at, $3), \
                 txt_missing_since = null, \
                 error = null \
             where tenant_id = $1 and id = $2 and state = 'pending_certificate' \
               and (last_attempt_at is null or last_attempt_at <= last_checked_at)",
        )
        .bind(tenant)
        .bind(id)
        .bind(now)
        .execute(&mut *tx)
        .await;
        match res {
            Ok(done) if done.rows_affected() == 1 => {
                // The host is now held: every other pending row of it (other tenants; a tenant
                // has one row per host) fails, so no older proof can win later.
                sqlx::query(
                    "update app_domains \
                     set state = 'failed'::app_domain_state, \
                         pending_expires_at = null, \
                         error = $3 \
                     where host = $1 and state in ('pending_dns', 'pending_certificate') \
                       and tenant_id <> $2",
                )
                .bind(host)
                .bind(tenant)
                .bind(DOMAIN_IN_USE_ERROR)
                .execute(&mut *tx)
                .await?;
                crate::gateway_invalidations::postgres::record_in(
                    &mut tx,
                    &crate::gateway_invalidations::NewInvalidation::domain_changed(
                        tenant,
                        Some(app),
                        Some(host),
                    ),
                )
                .await?;
                tx.commit().await?;
                Ok(Some(Activation {
                    tenant_id: tenant,
                    app_node_id: app,
                    first,
                }))
            }
            Ok(_) => {
                tx.rollback().await?;
                Ok(None)
            }
            Err(e) if is_unique_violation(&e) => {
                // Another tenant already activated this host concurrently.
                tx.rollback().await?;
                let mut ftx = begin_tenant(&self.pool, tenant).await?;
                let _ = sqlx::query(
                    "update app_domains \
                     set state = 'failed'::app_domain_state, \
                         pending_expires_at = null, \
                         error = $3 \
                     where tenant_id = $1 and id = $2 and state = 'pending_certificate'",
                )
                .bind(tenant)
                .bind(id)
                .bind(DOMAIN_IN_USE_ERROR)
                .execute(&mut *ftx)
                .await;
                let _ = ftx.commit().await;
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }

    async fn expire_pending(&self, now: OffsetDateTime, limit: u32) -> Result<u64> {
        let mut tx = begin_system(&self.pool).await?;
        let done = sqlx::query(
            "update app_domains d \
             set state = 'failed'::app_domain_state, \
                 pending_expires_at = null, \
                 error = $2 \
             where (d.tenant_id, d.id) in ( \
                 select tenant_id, id from app_domains \
                 where state in ('pending_dns', 'pending_certificate') \
                   and pending_expires_at <= $1 \
                 order by pending_expires_at \
                 limit $3 \
                 for update skip locked \
             )",
        )
        .bind(now)
        .bind(PENDING_EXPIRED_ERROR)
        .bind(i64::from(limit))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected())
    }

    async fn due_for_verification(
        &self,
        now: OffsetDateTime,
        pending_recheck: time::Duration,
        active_recheck: time::Duration,
        limit: u32,
    ) -> Result<Vec<DomainRow>> {
        let pending_before = now - pending_recheck;
        let active_before = now - active_recheck;
        let retry_before =
            now - active_recheck.min(time::Duration::minutes(UNANSWERED_RETRY_MINUTES));
        let mut tx = begin_system(&self.pool).await?;
        let rows = sqlx::query(
            "select d.tenant_id, d.id, d.app_node_id, d.host, d.state::text as state, \
                d.txt_token_hash, d.txt_token, d.error, d.certificate_expires_at, \
                d.pending_expires_at, d.last_checked_at, d.txt_missing_since, d.activated_at, \
                d.last_attempt_at, d.created_kind, d.created_by, d.created_obo, d.created_at \
             from app_domains d \
             join nodes n on n.tenant_id = d.tenant_id and n.id = d.app_node_id \
             where (d.state in ('pending_dns', 'pending_certificate') \
                    and n.trashed_at is null \
                    and (d.pending_expires_at is null or d.pending_expires_at > $1) \
                    and (greatest(d.last_checked_at, d.last_attempt_at) is null \
                         or greatest(d.last_checked_at, d.last_attempt_at) <= $2)) \
                or (d.state = 'active' \
                    and (greatest(d.last_checked_at, d.last_attempt_at) is null \
                         or greatest(d.last_checked_at, d.last_attempt_at) <= $3 \
                         or (d.last_attempt_at > coalesce(d.last_checked_at, '-infinity') \
                             and d.last_attempt_at <= $5))) \
             order by greatest(d.last_checked_at, d.last_attempt_at) nulls first, d.id \
             limit $4",
        )
        .bind(now)
        .bind(pending_before)
        .bind(active_before)
        .bind(i64::from(limit))
        .bind(retry_before)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(domain_row).collect()
    }

    async fn record_check(&self, tenant: TenantId, id: Uuid, update: CheckUpdate) -> Result<()> {
        // PendingVerified: one system transaction reads the host, checks that no other tenant
        // holds it as active, moves the row on, and moves every other tenant's
        // `pending_certificate` row of the host back to `pending_dns` (the newest proof decides;
        // Kimi review of W-5, finding 1). It writes only rows of that one host.
        if let CheckUpdate::PendingVerified { now } = update {
            let mut stx = begin_system(&self.pool).await?;
            let host: Option<String> = sqlx::query_scalar(
                "select host from app_domains \
                 where tenant_id = $1 and id = $2 and state = 'pending_dns'",
            )
            .bind(tenant)
            .bind(id)
            .fetch_optional(&mut *stx)
            .await?;
            let Some(host) = host else {
                stx.rollback().await?;
                return Ok(());
            };
            lock_host(&mut stx, &host).await?;
            // Under the host lock (taken before any row lock, as activation does, so the two never
            // wait for each other in opposite order): the row may have changed while this waited.
            // A newer check of this row (records missing) wins over this older proof.
            let still_pending: Option<i32> = sqlx::query_scalar(
                "select 1 from app_domains \
                 where tenant_id = $1 and id = $2 and state = 'pending_dns' and host = $3 \
                   and (last_checked_at is null or last_checked_at <= $4) \
                 for update",
            )
            .bind(tenant)
            .bind(id)
            .bind(&host)
            .bind(now)
            .fetch_optional(&mut *stx)
            .await?;
            if still_pending.is_none() {
                stx.rollback().await?;
                return Ok(());
            }
            // A proof of another tenant at least as new as this one wins: an older proof never
            // supersedes a newer one.
            let newer_elsewhere: bool = sqlx::query_scalar(
                "select exists (select 1 from app_domains \
                 where host = $1 and state = 'pending_certificate' and tenant_id <> $2 \
                   and last_checked_at >= $3)",
            )
            .bind(&host)
            .bind(tenant)
            .bind(now)
            .fetch_one(&mut *stx)
            .await?;
            let active_elsewhere: bool = sqlx::query_scalar(
                "select exists (select 1 from app_domains \
                 where host = $1 and state = 'active' \
                   and not (tenant_id = $2 and id = $3))",
            )
            .bind(&host)
            .bind(tenant)
            .bind(id)
            .fetch_one(&mut *stx)
            .await?;
            if newer_elsewhere && !active_elsewhere {
                sqlx::query(
                    "update app_domains \
                     set last_checked_at = $3, error = $4 \
                     where tenant_id = $1 and id = $2 and state = 'pending_dns'",
                )
                .bind(tenant)
                .bind(id)
                .bind(now)
                .bind(PROOF_SUPERSEDED_ERROR)
                .execute(&mut *stx)
                .await?;
            } else if active_elsewhere {
                sqlx::query(
                    "update app_domains \
                     set state = 'failed'::app_domain_state, \
                         pending_expires_at = null, \
                         last_checked_at = $3, \
                         error = $4 \
                     where tenant_id = $1 and id = $2 and state = 'pending_dns'",
                )
                .bind(tenant)
                .bind(id)
                .bind(now)
                .bind(DOMAIN_IN_USE_ERROR)
                .execute(&mut *stx)
                .await?;
            } else {
                sqlx::query(
                    "update app_domains \
                     set state = 'pending_certificate'::app_domain_state, \
                         last_checked_at = $3, \
                         error = null \
                     where tenant_id = $1 and id = $2 and state = 'pending_dns'",
                )
                .bind(tenant)
                .bind(id)
                .bind(now)
                .execute(&mut *stx)
                .await?;
                sqlx::query(
                    "update app_domains \
                     set state = 'pending_dns'::app_domain_state, \
                         error = $3 \
                     where host = $1 and state = 'pending_certificate' and tenant_id <> $2 \
                       and (last_checked_at is null or last_checked_at < $4)",
                )
                .bind(&host)
                .bind(tenant)
                .bind(PROOF_SUPERSEDED_ERROR)
                .bind(now)
                .execute(&mut *stx)
                .await?;
                // The next request can activate it: a gateway may keep that nobody could.
                crate::gateway_invalidations::postgres::record_in(
                    &mut stx,
                    &crate::gateway_invalidations::NewInvalidation::domain_changed(
                        tenant,
                        None,
                        Some(&host),
                    ),
                )
                .await?;
            }
            stx.commit().await?;
            return Ok(());
        }

        let mut tx = begin_tenant(&self.pool, tenant).await?;
        if let CheckUpdate::Unreachable { now } = update {
            // No answer, no proof: only the due queue moves on (no host lock needed). An
            // `active` row shows why sign-in on it waits (T-196).
            sqlx::query(
                "update app_domains \
                 set last_attempt_at = greatest(last_attempt_at, $3), \
                     error = case when state = 'active' \
                         and (last_checked_at is null or last_checked_at < $3) \
                         then $4 else error end \
                 where tenant_id = $1 and id = $2",
            )
            .bind(tenant)
            .bind(id)
            .bind(now)
            .bind(NO_ANSWER_WARNING)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(());
        }
        // The same host lock as verification and activation (the tenant's own row names it).
        // Every update below applies only when the row has no newer check (`last_checked_at <=
        // now`): a slow, older DNS answer never overrides a newer one (Kimi review 2 of W-5).
        sqlx::query(
            "select pg_advisory_xact_lock(hashtext('app_domain_host'), hashtext(host)) \
             from app_domains where tenant_id = $1 and id = $2",
        )
        .bind(tenant)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        match update {
            CheckUpdate::PendingVerified { .. } => unreachable!(),
            CheckUpdate::PendingStillWaiting { now, error }
            | CheckUpdate::CertificateLost { now, error } => {
                // Records missing at `now`: the row goes (back) to `pending_dns` from any live
                // state whose proof is older, also when an older proof moved it on meanwhile
                // (verified, or even activated; Kimi re-check of the W-5 review fixes).
                let row: Option<(NodeId, String)> = sqlx::query_as(
                    "update app_domains \
                     set state = 'pending_dns'::app_domain_state, \
                         last_checked_at = $3, \
                         error = $4, \
                         pending_expires_at = coalesce(pending_expires_at, $5), \
                         txt_missing_since = null \
                     where tenant_id = $1 and id = $2 \
                       and state in ('pending_dns', 'pending_certificate', 'active') \
                       and (last_checked_at is null or last_checked_at <= $3) \
                     returning app_node_id, host",
                )
                .bind(tenant)
                .bind(id)
                .bind(now)
                .bind(error)
                .bind(now + time::Duration::days(PENDING_EXPIRY_DAYS))
                .fetch_optional(&mut *tx)
                .await?;
                if let Some((app, host)) = row {
                    crate::gateway_invalidations::postgres::record_in(
                        &mut tx,
                        &crate::gateway_invalidations::NewInvalidation::domain_changed(
                            tenant,
                            Some(app),
                            Some(&host),
                        ),
                    )
                    .await?;
                }
            }
            CheckUpdate::CertificateStillVerified { now } => {
                let row: Option<(NodeId, String)> = sqlx::query_as(
                    "update app_domains \
                     set last_checked_at = $3, error = null \
                     where tenant_id = $1 and id = $2 and state = 'pending_certificate' \
                       and (last_checked_at is null or last_checked_at <= $3) \
                     returning app_node_id, host",
                )
                .bind(tenant)
                .bind(id)
                .bind(now)
                .fetch_optional(&mut *tx)
                .await?;
                // After a check without an answer nobody could activate it.
                if let Some((app, host)) = row {
                    crate::gateway_invalidations::postgres::record_in(
                        &mut tx,
                        &crate::gateway_invalidations::NewInvalidation::domain_changed(
                            tenant,
                            Some(app),
                            Some(&host),
                        ),
                    )
                    .await?;
                }
            }
            CheckUpdate::ActiveVerified { now } => {
                sqlx::query(
                    "update app_domains \
                     set last_checked_at = $3, txt_missing_since = null, error = null \
                     where tenant_id = $1 and id = $2 and state = 'active' \
                       and (last_checked_at is null or last_checked_at <= $3)",
                )
                .bind(tenant)
                .bind(id)
                .bind(now)
                .execute(&mut *tx)
                .await?;
            }
            CheckUpdate::ActiveTxtMissing { now, first_seen } => {
                sqlx::query(
                    "update app_domains \
                     set last_checked_at = $3, txt_missing_since = $4, error = $5 \
                     where tenant_id = $1 and id = $2 and state = 'active' \
                       and (last_checked_at is null or last_checked_at <= $3)",
                )
                .bind(tenant)
                .bind(id)
                .bind(now)
                .bind(first_seen)
                .bind(TXT_MISSING_WARNING)
                .execute(&mut *tx)
                .await?;
            }
            CheckUpdate::ActiveRevoked {
                now,
                pending_expires_at,
            } => {
                revoke_active(
                    &mut tx,
                    tenant,
                    id,
                    now,
                    pending_expires_at,
                    TXT_MISSING_REVOKED_ERROR,
                )
                .await?;
            }
            CheckUpdate::ActiveCnameLost {
                now,
                pending_expires_at,
            } => {
                revoke_active(
                    &mut tx,
                    tenant,
                    id,
                    now,
                    pending_expires_at,
                    CNAME_LOST_ERROR,
                )
                .await?;
            }
            CheckUpdate::ActiveUnanswered {
                now,
                answered_before,
                pending_expires_at,
            } => {
                // No answered check for the grace period (T-196): back to `pending_dns`, unless
                // an answer arrived meanwhile. `now` is an attempt, not a proof time.
                let row: Option<(NodeId, String)> = sqlx::query_as(
                    "update app_domains \
                     set state = 'pending_dns'::app_domain_state, \
                         pending_expires_at = $4, \
                         txt_missing_since = null, \
                         last_attempt_at = greatest(last_attempt_at, $3), \
                         error = $5 \
                     where tenant_id = $1 and id = $2 and state = 'active' \
                       and (last_checked_at is null or last_checked_at <= $6) \
                     returning app_node_id, host",
                )
                .bind(tenant)
                .bind(id)
                .bind(now)
                .bind(pending_expires_at)
                .bind(NO_ANSWER_REVOKED_ERROR)
                .bind(answered_before)
                .fetch_optional(&mut *tx)
                .await?;
                if let Some((app, host)) = row {
                    crate::gateway_invalidations::postgres::record_in(
                        &mut tx,
                        &crate::gateway_invalidations::NewInvalidation::domain_changed(
                            tenant,
                            Some(app),
                            Some(&host),
                        ),
                    )
                    .await?;
                }
            }
            CheckUpdate::Unreachable { .. } => unreachable!("handled above"),
        }
        tx.commit().await?;
        Ok(())
    }

    async fn lookup_active(&self, host: &str) -> Result<Option<(TenantId, NodeId)>> {
        let row: Option<(TenantId, NodeId)> =
            sqlx::query_as("select tenant_id, app_node_id from ruum_app_domain_lookup($1)")
                .bind(host)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row)
    }
}
