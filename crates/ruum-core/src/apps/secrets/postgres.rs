//! The Postgres [`SecretStore`]: `app_secrets` (migration 0011, `changed_at` of 0022),
//! `app_secret_values` and `app_secret_floors` (0022). Every statement filters by `tenant_id`
//! and runs in a transaction of the tenant (forced row-level security); only
//! [`SecretStore::due`] reads every tenant, as the system. A write locks its row (`for
//! update`), so two writes of one secret take turns, and stores the row, the values and the
//! journal entry in one transaction.

use super::memory::{
    adopt_kind, apply_preview, bump, follow_declaration, follows_declaration, new_row, reschedule,
    takes_entered_place,
};
use super::*;
use crate::actor::{PrincipalKind, PrincipalRef};
use crate::ids::{PrincipalId, UserId};
use crate::journal::postgres::{append, begin_tenant};
use crate::journal::{EventType, NewEntry};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

/// The advisory lock of an app's places (entered values and names), taken after the row lock.
const PLACES_LOCK: &str = "select pg_advisory_xact_lock(hashtextextended('app-secret-places:' \
    || $1::text || ':' || $2::text, 0))";

/// The Postgres store.
#[derive(Clone, Debug)]
pub struct PgSecretStore {
    pool: sqlx::PgPool,
}

impl PgSecretStore {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self { pool }
    }
}

const COLUMNS: &str = "tenant_id, app_node_id, name, kind::text as kind, preview, generator, \
    rotate_days, overlap_hours, vault_version, set_at, rotated_at, next_rotation_at, set_kind, \
    set_by, set_obo, changed_at, revision, max_version";

fn secret_row(r: &PgRow) -> Result<SecretRow> {
    let kind: String = r.try_get("kind")?;
    let set_kind: Option<PrincipalKind> = r.try_get("set_kind")?;
    let set_by: Option<Uuid> = r.try_get("set_by")?;
    let set_obo: Option<Uuid> = r.try_get("set_obo")?;
    Ok(SecretRow {
        tenant_id: r.try_get("tenant_id")?,
        app_node_id: r.try_get("app_node_id")?,
        name: r.try_get("name")?,
        kind: SecretKind::parse(&kind)
            .ok_or_else(|| Error::Internal(format!("unknown secret kind {kind}")))?,
        preview: r.try_get("preview")?,
        generator: r.try_get("generator")?,
        rotate_days: r.try_get("rotate_days")?,
        overlap_hours: r.try_get("overlap_hours")?,
        version: r.try_get("vault_version")?,
        set_at: r.try_get("set_at")?,
        rotated_at: r.try_get("rotated_at")?,
        next_rotation_at: r.try_get("next_rotation_at")?,
        set_by: match (set_kind, set_by) {
            (Some(kind), Some(id)) => Some(Actor {
                actor: PrincipalRef {
                    kind,
                    id: PrincipalId(id),
                },
                on_behalf_of: set_obo.map(UserId),
            }),
            _ => None,
        },
        changed_at: r.try_get("changed_at")?,
        revision: r.try_get("revision")?,
        max_version: r.try_get("max_version")?,
    })
}

fn value_row(r: &PgRow) -> Result<SealedValue> {
    let env: String = r.try_get("environment")?;
    Ok(SealedValue {
        name: r.try_get("name")?,
        environment: Environment::parse(&env)
            .ok_or_else(|| Error::Internal(format!("unknown environment {env}")))?,
        version: r.try_get("version")?,
        sealed: r.try_get("sealed")?,
        expires_at: r.try_get("expires_at")?,
    })
}

fn fk_violation(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.code().as_deref() == Some("23503"))
}

async fn begin_system(pool: &sqlx::PgPool) -> Result<sqlx::Transaction<'static, sqlx::Postgres>> {
    let mut tx = pool.begin().await?;
    sqlx::query("select set_config('ruum.system', 'on', true)")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

/// The values of one secret and environment, in the caller's transaction.
const VALUE_WHERE: &str = "tenant_id = $1 and app_node_id = $2 and name = $3 \
    and environment = $4::text::app_environment";

#[async_trait]
impl SecretStore for PgSecretStore {
    async fn rows(&self, tenant: TenantId, app: NodeId) -> Result<Vec<SecretRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {COLUMNS} from app_secrets where tenant_id = $1 and app_node_id = $2 \
             order by name"
        )))
        .bind(tenant)
        .bind(app)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(secret_row).collect()
    }

    async fn values(&self, tenant: TenantId, app: NodeId) -> Result<Vec<SealedValue>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(
            "select name, environment::text as environment, version, sealed, expires_at \
             from app_secret_values where tenant_id = $1 and app_node_id = $2 \
             order by name, environment, version",
        )
        .bind(tenant)
        .bind(app)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(value_row).collect()
    }

    async fn write(&self, ctx: &Context, app: NodeId, w: Write) -> Result<SecretRow> {
        let tenant = ctx.tenant;
        let d = &w.declared;
        let now = crate::now();
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let fresh = new_row(tenant, app, d);
        // Only a value or a preview flag makes a missing row, with its counter at the app's
        // floor (second review of W-4, B).
        let mut made = false;
        if makes_row(&w.change) {
            let inserted = sqlx::query(
                "insert into app_secrets (tenant_id, app_node_id, name, kind, generator, \
                 rotate_days, overlap_hours, max_version) values ($1, $2, $3, \
                 $4::text::app_secret_kind, $5, $6, $7, coalesce((select max_version from \
                 app_secret_floors where tenant_id = $1 and app_node_id = $2), 0)) \
                 on conflict (tenant_id, app_node_id, name) do nothing",
            )
            .bind(tenant)
            .bind(app)
            .bind(&d.name)
            .bind(d.kind.as_str())
            .bind(&fresh.generator)
            .bind(fresh.rotate_days)
            .bind(fresh.overlap_hours)
            .execute(&mut *tx)
            .await;
            match inserted {
                Ok(r) => made = r.rows_affected() == 1,
                Err(e) if fk_violation(&e) => return Err(Error::not_found("app")),
                Err(e) => return Err(e.into()),
            }
        }
        let stored = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {COLUMNS} from app_secrets where tenant_id = $1 and app_node_id = $2 \
             and name = $3 for update"
        )))
        .bind(tenant)
        .bind(app)
        .bind(&d.name)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(stored) = stored else {
            // The other changes have nothing to do on a missing row.
            return Ok(fresh);
        };
        // A new name takes a place of the app's limit. Writes that make a row wait for one
        // another on the lock of the app's places, so two of them cannot both pass the count;
        // a refused write rolls its row back.
        if made {
            sqlx::query(PLACES_LOCK)
                .bind(tenant)
                .bind(app)
                .execute(&mut *tx)
                .await?;
            let names: i64 = sqlx::query_scalar(
                "select count(*) from app_secrets where tenant_id = $1 and app_node_id = $2",
            )
            .bind(tenant)
            .bind(app)
            .fetch_one(&mut *tx)
            .await?;
            if usize::try_from(names).unwrap_or(usize::MAX) > MAX_SECRET_NAMES {
                return Err(too_many_names());
            }
        }
        let mut row = secret_row(&stored)?;
        // A row this write made read the floor when its insert began: a removal of the same name
        // that was open then (its insert waited for it) raised the floor after that. Under the
        // row lock the counter starts at the floor as it is now, so a version is never used
        // twice (Kimi re-check r1 of W-4, finding 1).
        if made {
            let floor: Option<i32> = sqlx::query_scalar(
                "select max_version from app_secret_floors where tenant_id = $1 \
                 and app_node_id = $2",
            )
            .bind(tenant)
            .bind(app)
            .fetch_optional(&mut *tx)
            .await?;
            row.max_version = row.max_version.max(floor.unwrap_or(0));
        }
        // A prune leaves a row with a live value alone.
        if matches!(w.change, Change::Prune) && row.version.is_some() {
            tx.commit().await?;
            return Ok(row);
        }
        // A row without any value takes the declared kind (review of W-4, finding 2).
        if !matches!(w.change, Change::Postpone(_)) && row.kind != d.kind {
            let holds: bool = row.version.is_some()
                || sqlx::query_scalar(
                    "select exists (select 1 from app_secret_values where tenant_id = $1 \
                     and app_node_id = $2 and name = $3)",
                )
                .bind(tenant)
                .bind(app)
                .bind(&d.name)
                .fetch_one(&mut *tx)
                .await?;
            if holds {
                return Err(kind_conflict(&d.name, row.kind));
            }
            adopt_kind(&mut row, d);
        }
        // The first live value of an entered secret takes a place of the app's limit (review
        // of W-4, finding 5). Writes that take a place wait for one another on a lock of the
        // app, so two of them cannot both pass the count.
        if takes_entered_place(&row, &w.change) {
            sqlx::query(PLACES_LOCK)
                .bind(tenant)
                .bind(app)
                .execute(&mut *tx)
                .await?;
            let taken: i64 = sqlx::query_scalar(
                "select count(*) from app_secrets where tenant_id = $1 and app_node_id = $2 \
                 and name <> $3 and kind = 'entered' and vault_version is not null",
            )
            .bind(tenant)
            .bind(app)
            .bind(&d.name)
            .fetch_one(&mut *tx)
            .await?;
            if usize::try_from(taken).unwrap_or(usize::MAX) >= MAX_ENTERED_VALUES {
                return Err(too_many_values());
            }
        }
        // A scheduled rotation claims its slot under the row lock (Kimi review of W-4, 3).
        if let Some(at) = w.if_due
            && row.next_rotation_at != Some(at)
        {
            return Err(rotation_taken(&d.name));
        }
        if (w.also_preview.is_some() || matches!(w.change, Change::Preview(_)))
            && row.kind != SecretKind::Entered
        {
            return Err(kind_conflict(&d.name, row.kind));
        }
        let before = (row.rotate_days, row.next_rotation_at);
        if follows_declaration(&w.change) {
            follow_declaration(&mut row, d);
        }
        let mut preview_by: Option<Uuid> = None;
        let mut events: Vec<Value> = w.event.clone().into_iter().collect();
        // Users only (`setAppSecret`): the user who turned the flag on.
        let user = || match ctx.actor.actor.kind {
            PrincipalKind::User if ctx.actor.on_behalf_of.is_none() => Ok(ctx.actor.actor.id.0),
            _ => Err(Error::user_required()),
        };
        match &w.change {
            Change::Value {
                environment,
                sealed,
                version: expected,
                previous_until,
                rotated,
                next_rotation_at,
            } => {
                let env = environment.as_str();
                // The value was sealed for this version; a concurrent write took it first. The
                // counter of the locked row is never lowered, so a version is used once.
                let version = row.max_version + 1;
                if version != *expected {
                    return Err(version_conflict(&d.name));
                }
                row.max_version = version;
                // An older previous value goes; the current one becomes the previous one.
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "delete from app_secret_values where {VALUE_WHERE} and expires_at is not null"
                )))
                .bind(tenant)
                .bind(app)
                .bind(&d.name)
                .bind(env)
                .execute(&mut *tx)
                .await?;
                match previous_until {
                    Some(until) => {
                        sqlx::query(sqlx::AssertSqlSafe(format!(
                            "update app_secret_values set expires_at = $5 \
                             where {VALUE_WHERE} and expires_at is null"
                        )))
                        .bind(tenant)
                        .bind(app)
                        .bind(&d.name)
                        .bind(env)
                        .bind(until)
                        .execute(&mut *tx)
                        .await?;
                    }
                    None => {
                        sqlx::query(sqlx::AssertSqlSafe(format!(
                            "delete from app_secret_values where {VALUE_WHERE}"
                        )))
                        .bind(tenant)
                        .bind(app)
                        .bind(&d.name)
                        .bind(env)
                        .execute(&mut *tx)
                        .await?;
                    }
                }
                sqlx::query(
                    "insert into app_secret_values (tenant_id, app_node_id, name, environment, \
                     version, sealed, key_id) values ($1, $2, $3, $4::text::app_environment, $5, \
                     $6, $7)",
                )
                .bind(tenant)
                .bind(app)
                .bind(&d.name)
                .bind(env)
                .bind(version)
                .bind(sealed)
                .bind(KEY_ID)
                .execute(&mut *tx)
                .await?;
                if *environment == Environment::Live {
                    row.version = Some(version);
                    if *rotated {
                        row.rotated_at = Some(now);
                    } else {
                        row.set_at = Some(now);
                        row.rotated_at = None;
                    }
                    row.set_by = Some(ctx.actor);
                    bump(&mut row, now);
                    row.next_rotation_at = *next_rotation_at;
                }
            }
            Change::Preview(p) => {
                // Who turned it on: only on a change from off to on (Kimi re-check of W-4).
                if *p && !row.preview {
                    preview_by = Some(user()?);
                }
                events.extend(apply_preview(&mut row, *p, now));
            }
            Change::Unschedule => row.next_rotation_at = None,
            Change::Options => reschedule(&mut row, before, now),
            Change::Postpone(until) => row.next_rotation_at = Some(*until),
            Change::Remove | Change::Prune => {
                sqlx::query(
                    "delete from app_secret_values where tenant_id = $1 and app_node_id = $2 \
                     and name = $3",
                )
                .bind(tenant)
                .bind(app)
                .bind(&d.name)
                .execute(&mut *tx)
                .await?;
                row.version = None;
                row.set_at = None;
                row.rotated_at = None;
                row.next_rotation_at = None;
                bump(&mut row, now);
            }
        }
        let removed = matches!(w.change, Change::Remove | Change::Prune);
        if let Some(p) = w.also_preview {
            if p && !row.preview {
                preview_by = Some(user()?);
            }
            events.extend(apply_preview(&mut row, p, now));
        }
        let (set_kind, set_by, set_obo) = match row.set_by {
            Some(a) => (
                Some(a.actor.kind),
                Some(a.actor.id.0),
                a.on_behalf_of.map(|u| u.0),
            ),
            None => (None, None, None),
        };
        if removed {
            // The row goes; its counter and revision stay in the app's floor (second review of
            // W-4, B).
            sqlx::query(
                "delete from app_secrets where tenant_id = $1 and app_node_id = $2 and name = $3",
            )
            .bind(tenant)
            .bind(app)
            .bind(&d.name)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "insert into app_secret_floors (tenant_id, app_node_id, max_version, revision) \
                 values ($1, $2, $3, $4) on conflict (tenant_id, app_node_id) do update set \
                 max_version = greatest(app_secret_floors.max_version, excluded.max_version), \
                 revision = app_secret_floors.revision + excluded.revision",
            )
            .bind(tenant)
            .bind(app)
            .bind(row.max_version)
            .bind(row.revision)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "update app_secrets set generator = $4, rotate_days = $5, overlap_hours = $6, \
             preview = $7, preview_set_by = coalesce($8, preview_set_by), vault_version = $9, \
             set_at = $10, rotated_at = $11, next_rotation_at = $12, set_kind = $13, \
             set_by = $14, set_obo = $15, changed_at = $16, revision = $17, max_version = $18, \
             kind = $19::text::app_secret_kind \
             where tenant_id = $1 and app_node_id = $2 and name = $3",
            )
            .bind(tenant)
            .bind(app)
            .bind(&d.name)
            .bind(&row.generator)
            .bind(row.rotate_days)
            .bind(row.overlap_hours)
            .bind(row.preview)
            .bind(preview_by)
            .bind(row.version)
            .bind(row.set_at)
            .bind(row.rotated_at)
            .bind(row.next_rotation_at)
            .bind(set_kind)
            .bind(set_by)
            .bind(set_obo)
            .bind(row.changed_at)
            .bind(row.revision)
            .bind(row.max_version)
            .bind(row.kind.as_str())
            .execute(&mut *tx)
            .await?;
        }
        for data in events {
            append(
                &mut tx,
                ctx,
                NewEntry {
                    node_id: Some(app),
                    revision: None,
                    event: EventType::AppSecretChanged,
                    data,
                },
            )
            .await?;
        }
        tx.commit().await?;
        Ok(row)
    }

    async fn revision(&self, tenant: TenantId, app: NodeId) -> Result<i64> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rev: i64 = sqlx::query_scalar(
            "select (coalesce((select sum(revision) from app_secrets \
             where tenant_id = $1 and app_node_id = $2), 0) \
             + coalesce((select revision from app_secret_floors \
             where tenant_id = $1 and app_node_id = $2), 0))::bigint",
        )
        .bind(tenant)
        .bind(app)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rev)
    }

    async fn values_revision(&self, tenant: TenantId, app: NodeId) -> Result<(i64, i64)> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let both: (i64, i64) = sqlx::query_as(
            "select (coalesce(sum(revision), 0) + coalesce((select revision from \
             app_secret_floors where tenant_id = $1 and app_node_id = $2), 0))::bigint, \
             coalesce(sum(max_version), 0)::bigint \
             from app_secrets where tenant_id = $1 and app_node_id = $2",
        )
        .bind(tenant)
        .bind(app)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(both)
    }

    async fn floor(&self, tenant: TenantId, app: NodeId) -> Result<i32> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let floor: Option<i32> = sqlx::query_scalar(
            "select max_version from app_secret_floors where tenant_id = $1 and app_node_id = $2",
        )
        .bind(tenant)
        .bind(app)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(floor.unwrap_or(0))
    }

    async fn due(
        &self,
        now: OffsetDateTime,
        limit: u32,
    ) -> Result<Vec<(TenantId, NodeId, String, OffsetDateTime)>> {
        let mut tx = begin_system(&self.pool).await?;
        let rows = sqlx::query(
            "select tenant_id, app_node_id, name, next_rotation_at from app_secrets \
             where next_rotation_at <= $1 order by next_rotation_at limit $2",
        )
        .bind(now)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter()
            .map(|r| {
                Ok((
                    r.try_get("tenant_id")?,
                    r.try_get("app_node_id")?,
                    r.try_get("name")?,
                    r.try_get("next_rotation_at")?,
                ))
            })
            .collect()
    }

    async fn delete_app(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        for stmt in [
            "delete from app_secret_values where tenant_id = $1 and app_node_id = $2",
            "delete from app_secrets where tenant_id = $1 and app_node_id = $2",
            "delete from app_secret_floors where tenant_id = $1 and app_node_id = $2",
        ] {
            sqlx::query(stmt)
                .bind(tenant)
                .bind(app)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
