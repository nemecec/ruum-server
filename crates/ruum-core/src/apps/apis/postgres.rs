//! Postgres [`ApiKeyStore`] (table `app_api_keys` of migration 0011). Every query filters by
//! `tenant_id` and runs in a tenant transaction (`begin_tenant`, forced row-level security).
//! Writes store the row and its journal entry (`app.api_key_created`, `app.api_key_revoked`) in
//! the same transaction.

use super::*;
use crate::actor::{PrincipalKind, PrincipalRef};
use crate::ids::PrincipalId;
use crate::journal::postgres::{append, begin_tenant};
use crate::journal::{ChangeInfo, EventType, NewEntry};
use sqlx::Row;
use sqlx::postgres::PgRow;

/// The Postgres store of `app_api_keys`.
#[derive(Clone, Debug)]
pub struct PgApiKeyStore {
    pool: sqlx::PgPool,
}

impl PgApiKeyStore {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self { pool }
    }
}

const COLUMNS: &str = "tenant_id, id, app_node_id, name, prefix, key_hash, api, scopes, \
    rate_limit_per_minute, expires_at, last_used_at, created_by, created_at, \
    revoked_at, revoked_kind, revoked_by, revoked_obo";

fn key_row(r: &PgRow) -> Result<ApiKeyRow> {
    let hash_vec: Vec<u8> = r.try_get("key_hash")?;
    let key_hash: [u8; 32] = hash_vec
        .try_into()
        .map_err(|_| Error::Internal("app_api_keys.key_hash is not 32 bytes".to_string()))?;
    let revoked_at: Option<OffsetDateTime> = r.try_get("revoked_at")?;
    let revoked_kind: Option<PrincipalKind> = r.try_get("revoked_kind")?;
    let revoked_by_id: Option<Uuid> = r.try_get("revoked_by")?;
    let revoked_obo: Option<Uuid> = r.try_get("revoked_obo")?;
    let revoked_by = match (revoked_kind, revoked_by_id) {
        (Some(kind), Some(id)) => Some(Actor {
            actor: PrincipalRef {
                kind,
                id: PrincipalId(id),
            },
            on_behalf_of: revoked_obo.map(UserId),
        }),
        _ => None,
    };
    Ok(ApiKeyRow {
        tenant_id: r.try_get("tenant_id")?,
        id: r.try_get("id")?,
        app_id: r.try_get("app_node_id")?,
        name: r.try_get("name")?,
        prefix: r.try_get("prefix")?,
        key_hash,
        api: r.try_get("api")?,
        scopes: r.try_get("scopes")?,
        rate_limit_per_minute: r.try_get("rate_limit_per_minute")?,
        expires_at: r.try_get("expires_at")?,
        last_used_at: r.try_get("last_used_at")?,
        created_by: UserId(r.try_get("created_by")?),
        created_at: r.try_get("created_at")?,
        revoked_at,
        revoked_by,
    })
}

fn unique_violation(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.code().as_deref() == Some("23505"))
}

fn fk_violation(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.code().as_deref() == Some("23503"))
}

async fn journal(
    conn: &mut sqlx::PgConnection,
    ctx: &Context,
    app: NodeId,
    event: EventType,
    data: Value,
) -> Result<ChangeInfo> {
    let e = append(
        conn,
        ctx,
        NewEntry {
            node_id: Some(app),
            revision: None,
            event,
            data,
        },
    )
    .await?;
    Ok(ChangeInfo {
        seq: Some(e.seq),
        actor: ctx.actor,
        at: e.at,
    })
}

#[async_trait]
impl ApiKeyStore for PgApiKeyStore {
    async fn insert(&self, ctx: &Context, key: NewApiKey) -> Result<Written<ApiKeyRow>> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        // Serialize key creation per app so concurrent creates cannot pass the active-key cap.
        sqlx::query(
            "select pg_advisory_xact_lock(hashtext('app_api_key_app'), hashtext($1::text))",
        )
        .bind(key.app_id)
        .execute(&mut *tx)
        .await?;
        let active: i64 = sqlx::query_scalar(
            "select count(*) from app_api_keys \
             where tenant_id = $1 and app_node_id = $2 \
               and revoked_at is null and expires_at > $3",
        )
        .bind(ctx.tenant)
        .bind(key.app_id)
        .bind(key.created_at)
        .fetch_one(&mut *tx)
        .await?;
        if active >= MAX_ACTIVE_API_KEYS_PER_APP as i64 {
            tx.rollback().await?;
            return Err(active_key_limit_error());
        }
        let inserted = sqlx::query(sqlx::AssertSqlSafe(format!(
            "insert into app_api_keys (tenant_id, id, app_node_id, name, prefix, key_hash, api, \
             scopes, rate_limit_per_minute, expires_at, created_by, created_at) \
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
             returning {COLUMNS}"
        )))
        .bind(ctx.tenant)
        .bind(key.id)
        .bind(key.app_id)
        .bind(&key.name)
        .bind(&key.prefix)
        .bind(key.key_hash.as_slice())
        .bind(&key.api)
        .bind(&key.scopes)
        .bind(key.rate_limit_per_minute)
        .bind(key.expires_at)
        .bind(key.created_by.0)
        .bind(key.created_at)
        .fetch_one(&mut *tx)
        .await;
        let row = match inserted {
            Ok(r) => key_row(&r)?,
            Err(e) if unique_violation(&e) => {
                return Err(Error::api(
                    ErrorCode::Conflict,
                    "an API key with this hash already exists",
                ));
            }
            Err(e) if fk_violation(&e) => return Err(Error::not_found("app")),
            Err(e) => return Err(e.into()),
        };
        let change = journal(
            &mut tx,
            ctx,
            row.app_id,
            EventType::AppApiKeyCreated,
            created_event_data(&row),
        )
        .await?;
        tx.commit().await?;
        Ok(Written { value: row, change })
    }

    async fn get(&self, tenant: TenantId, id: Uuid) -> Result<Option<ApiKeyRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {COLUMNS} from app_api_keys where tenant_id = $1 and id = $2"
        )))
        .bind(tenant)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.as_ref().map(key_row).transpose()
    }

    async fn list(
        &self,
        tenant: TenantId,
        app: NodeId,
        page: PageRequest,
    ) -> Result<Page<ApiKeyRow>> {
        let after = page.cursor.as_ref().map(parse_key_cursor).transpose()?;
        let limit = page.limit() as usize;
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {COLUMNS} from app_api_keys \
             where tenant_id = $1 and app_node_id = $2 \
             and ($3::uuid is null or id > $3) \
             order by id limit $4"
        )))
        .bind(tenant)
        .bind(app)
        .bind(after)
        .bind(limit as i64 + 1)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut items = rows.iter().map(key_row).collect::<Result<Vec<_>>>()?;
        let next_cursor = if items.len() > limit {
            items.truncate(limit);
            items.last().map(|k| key_cursor(k.id))
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }

    async fn revoke(
        &self,
        ctx: &Context,
        app: NodeId,
        id: Uuid,
    ) -> Result<Option<Option<Written<ApiKeyRow>>>> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        let existing = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {COLUMNS} from app_api_keys \
             where tenant_id = $1 and app_node_id = $2 and id = $3 for update"
        )))
        .bind(ctx.tenant)
        .bind(app)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(existing) = existing.as_ref().map(key_row).transpose()? else {
            tx.rollback().await?;
            return Ok(None);
        };
        if existing.revoked_at.is_some() {
            tx.commit().await?;
            return Ok(Some(None));
        }
        let now = crate::now();
        let updated = sqlx::query(sqlx::AssertSqlSafe(format!(
            "update app_api_keys \
             set revoked_at = $4, revoked_kind = $5, revoked_by = $6, revoked_obo = $7 \
             where tenant_id = $1 and app_node_id = $2 and id = $3 \
             returning {COLUMNS}"
        )))
        .bind(ctx.tenant)
        .bind(app)
        .bind(id)
        .bind(now)
        .bind(ctx.actor.actor.kind)
        .bind(ctx.actor.actor.id.0)
        .bind(ctx.actor.on_behalf_of.map(|u| u.0))
        .fetch_one(&mut *tx)
        .await?;
        let row = key_row(&updated)?;
        let change = journal(
            &mut tx,
            ctx,
            app,
            EventType::AppApiKeyRevoked,
            revoked_event_data(&row),
        )
        .await?;
        tx.commit().await?;
        Ok(Some(Some(Written { value: row, change })))
    }

    async fn touch_last_used(
        &self,
        tenant: TenantId,
        id: Uuid,
        at: OffsetDateTime,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let res = sqlx::query(
            "update app_api_keys set last_used_at = $3 \
             where tenant_id = $1 and id = $2 \
             and (last_used_at is null or last_used_at <= $3 - interval '60 seconds')",
        )
        .bind(tenant)
        .bind(id)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(res.rows_affected() > 0)
    }

    async fn remove_app(&self, tenant: TenantId, app: NodeId) -> Result<usize> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let res = sqlx::query("delete from app_api_keys where tenant_id = $1 and app_node_id = $2")
            .bind(tenant)
            .bind(app)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(res.rows_affected() as usize)
    }
}
