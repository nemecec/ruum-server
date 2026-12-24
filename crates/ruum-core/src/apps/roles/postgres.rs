//! The Postgres [`RoleStore`] (table `app_role_grants` of migration 0011). Every statement
//! filters by `tenant_id` and runs in a transaction of the tenant (forced row-level security).
//! A write stores the row, its journal entry and the outbox row of its tuple in one transaction,
//! then applies the outbox after the commit ([`outbox::apply_after_commit`]); a crash or an engine
//! failure leaves the outbox row to the worker, so the row and the tuple never stay apart.

use super::*;
use crate::authz::outbox;
use crate::identity::email_is;
use crate::journal::postgres::{append, begin_tenant};
use crate::journal::{ChangeInfo, EventType, NewEntry};
use sqlx::Row;
use sqlx::postgres::PgRow;

/// The most tuple updates in one outbox row of a purge (SpiceDB's limit per write is 1,000).
const PURGE_CHUNK: usize = 500;

/// The Postgres store.
#[derive(Clone, Debug)]
pub struct PgRoleStore {
    pool: sqlx::PgPool,
}

impl PgRoleStore {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self { pool }
    }
}

const COLUMNS: &str = "tenant_id, id, app_node_id, role, grantee_kind, grantee_id, \
    grantee_email, granted_kind, granted_by, granted_obo, created_at";

fn grant_row(r: &PgRow) -> Result<RoleGrant> {
    let kind: String = r.try_get("grantee_kind")?;
    let grantee = match kind.as_str() {
        "user" => Grantee::User {
            id: UserId(r.try_get("grantee_id")?),
        },
        "email" => Grantee::Email {
            email: r.try_get("grantee_email")?,
        },
        "tenant_members" => Grantee::TenantMembers,
        other => {
            return Err(Error::Internal(format!(
                "app role grant with an unknown grantee kind {other}"
            )));
        }
    };
    Ok(RoleGrant {
        tenant_id: r.try_get("tenant_id")?,
        id: r.try_get("id")?,
        app_id: r.try_get("app_node_id")?,
        role: r.try_get("role")?,
        grantee,
        granted_by: Actor {
            actor: crate::actor::PrincipalRef {
                kind: r.try_get("granted_kind")?,
                id: crate::ids::PrincipalId(r.try_get("granted_by")?),
            },
            on_behalf_of: r.try_get::<Option<Uuid>, _>("granted_obo")?.map(UserId),
        },
        created_at: r.try_get("created_at")?,
    })
}

/// The stored kind, user ID and email of a grantee.
fn grantee_columns(g: &Grantee) -> (&'static str, Option<Uuid>, Option<String>) {
    match g {
        Grantee::User { id } => ("user", Some(id.0), None),
        Grantee::Email { email } => ("email", None, Some(email.clone())),
        Grantee::TenantMembers => ("tenant_members", None, None),
    }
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

/// The rows of the app role part of `removeMember` (backlog S-43), in the caller's transaction
/// (which has set the tenant): deletes every grant of `user` in `tenant`, and with `email` (the
/// person's verified address) every grant that waits for it (card PEOPLE). `tenant_members`
/// grants stay. The caller writes the entries after its last row lock ([`journal_removed`]).
pub(crate) async fn delete_grants_of(
    conn: &mut sqlx::PgConnection,
    tenant: TenantId,
    user: UserId,
    email: Option<&str>,
) -> Result<Vec<RoleGrant>> {
    const THEIRS: &str = concat!(
        "tenant_id = $1 and ((grantee_kind = 'user' and grantee_id = $2) \
         or (grantee_kind = 'email' and ",
        email_is!("grantee_email", "$3"),
        "))"
    );
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "select 1 from app_role_grants where {THEIRS} order by id for update"
    )))
    .bind(tenant)
    .bind(user.0)
    .bind(email)
    .execute(&mut *conn)
    .await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "delete from app_role_grants where {THEIRS} returning {COLUMNS}"
    )))
    .bind(tenant)
    .bind(user.0)
    .bind(email)
    .fetch_all(&mut *conn)
    .await?;
    let mut gone = rows.iter().map(grant_row).collect::<Result<Vec<_>>>()?;
    gone.sort_by_key(|g| g.id);
    Ok(gone)
}

/// Writes an `app.role_revoked` entry for each grant of [`delete_grants_of`] and returns the
/// deletes of their `holder` tuples for the caller's outbox row (none for an email grant).
pub(crate) async fn journal_removed(
    conn: &mut sqlx::PgConnection,
    ctx: &Context,
    gone: &[RoleGrant],
) -> Result<Vec<RelationshipUpdate>> {
    let mut updates = Vec::new();
    for g in gone {
        journal(
            conn,
            ctx,
            g.app_id,
            EventType::AppRoleRevoked,
            event_data(g),
        )
        .await?;
        updates.extend(g.tuple().map(RelationshipUpdate::Delete));
    }
    Ok(updates)
}

/// Binds the email app role grants `ids` in `ctx.tenant` to `user` (backlog S-44), in the caller's
/// transaction, which has set the tenant and holds the rows
/// (`tenants::postgres::lock_waiting`: only grants on live app nodes). Returns the tuple updates
/// for the caller's outbox row and what was bound.
pub(crate) async fn bind_email_grants(
    conn: &mut sqlx::PgConnection,
    ctx: &Context,
    ids: &[Uuid],
    user: UserId,
) -> Result<(Vec<RelationshipUpdate>, BoundRoleGrants)> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "select {COLUMNS} from app_role_grants where tenant_id = $1 and id = any($2) order by id"
    )))
    .bind(ctx.tenant)
    .bind(ids)
    .fetch_all(&mut *conn)
    .await?;
    let grants = rows.iter().map(grant_row).collect::<Result<Vec<_>>>()?;
    let mut updates = Vec::new();
    let mut bound = BoundRoleGrants::default();
    for g in &grants {
        bound.grant_ids.push(g.id);
        if !bound.granted_by.contains(&g.granted_by.actor) {
            bound.granted_by.push(g.granted_by.actor);
        }
        journal(
            &mut *conn,
            ctx,
            g.app_id,
            EventType::AppRoleRevoked,
            event_data(g),
        )
        .await?;
        let held: bool = sqlx::query_scalar(
            "select exists (select 1 from app_role_grants where tenant_id = $1 \
             and app_node_id = $2 and role = $3 and grantee_kind = 'user' and grantee_id = $4)",
        )
        .bind(ctx.tenant)
        .bind(g.app_id)
        .bind(&g.role)
        .bind(user.0)
        .fetch_one(&mut *conn)
        .await?;
        if held {
            sqlx::query("delete from app_role_grants where tenant_id = $1 and id = $2")
                .bind(ctx.tenant)
                .bind(g.id)
                .execute(&mut *conn)
                .await?;
            continue;
        }
        sqlx::query(
            "update app_role_grants set grantee_kind = 'user', grantee_id = $3, \
             grantee_email = null where tenant_id = $1 and id = $2",
        )
        .bind(ctx.tenant)
        .bind(g.id)
        .bind(user.0)
        .execute(&mut *conn)
        .await?;
        let mut b = g.clone();
        b.grantee = Grantee::User { id: user };
        journal(
            &mut *conn,
            ctx,
            g.app_id,
            EventType::AppRoleGranted,
            event_data(&b),
        )
        .await?;
        updates.extend(b.tuple().map(RelationshipUpdate::Touch));
    }
    Ok((updates, bound))
}

impl PgRoleStore {
    /// Stores the updates in the outbox of `tx` (nothing for none).
    async fn enqueue(
        conn: &mut sqlx::PgConnection,
        tenant: TenantId,
        updates: &[RelationshipUpdate],
    ) -> Result<Option<i64>> {
        if updates.is_empty() {
            return Ok(None);
        }
        Ok(Some(outbox::enqueue(conn, tenant, updates).await?))
    }

    async fn after_commit(&self, authz: &dyn Authz, tenant: TenantId, id: Option<i64>) {
        if let Some(id) = id {
            outbox::apply_after_commit(&self.pool, authz, tenant, &[id]).await;
        }
    }

    async fn insert_in(
        &self,
        mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
        ctx: &Context,
        authz: &dyn Authz,
        grant: NewRoleGrant,
    ) -> Result<Written<RoleGrant>> {
        let (kind, user, email) = grantee_columns(&grant.stored_grantee());
        // The time of the insert, not of the transaction's start, which can be before a removal
        // that this call waited for (`left_at` in `tenants::postgres`).
        let inserted = sqlx::query(sqlx::AssertSqlSafe(format!(
            "insert into app_role_grants (tenant_id, id, app_node_id, role, grantee_kind, \
             grantee_id, grantee_email, granted_kind, granted_by, granted_obo, created_at) \
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, clock_timestamp()) returning {COLUMNS}"
        )))
        .bind(ctx.tenant)
        .bind(grant.id)
        .bind(grant.app_id)
        .bind(&grant.role)
        .bind(kind)
        .bind(user)
        .bind(email)
        .bind(ctx.actor.actor.kind)
        .bind(ctx.actor.actor.id.0)
        .bind(ctx.actor.on_behalf_of.map(|u| u.0))
        .fetch_one(&mut *tx)
        .await;
        let row = match inserted {
            Ok(r) => grant_row(&r)?,
            Err(e) if unique_violation(&e) => return Err(duplicate()),
            Err(e) if fk_violation(&e) => return Err(Error::not_found("app")),
            Err(e) => return Err(e.into()),
        };
        let change = journal(
            &mut tx,
            ctx,
            row.app_id,
            EventType::AppRoleGranted,
            event_data(&row),
        )
        .await?;
        let updates: Vec<RelationshipUpdate> = row
            .tuple()
            .into_iter()
            .map(RelationshipUpdate::Touch)
            .collect();
        let ob = Self::enqueue(&mut tx, ctx.tenant, &updates).await?;
        tx.commit().await?;
        self.after_commit(authz, ctx.tenant, ob).await;
        Ok(Written { value: row, change })
    }
}

#[async_trait]
impl RoleStore for PgRoleStore {
    async fn add(
        &self,
        ctx: &Context,
        authz: &dyn Authz,
        grant: NewRoleGrant,
    ) -> Result<Written<RoleGrant>> {
        let tx = begin_tenant(&self.pool, ctx.tenant).await?;
        self.insert_in(tx, ctx, authz, grant).await
    }

    async fn add_checked(
        &self,
        ctx: &Context,
        authz: &dyn Authz,
        grant: NewRoleGrant,
    ) -> Result<Written<RoleGrant>> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        if matches!(grant.grantee, Grantee::Email { .. }) {
            // A removal ends what waits for the person's address: under the limit lock it sees
            // this grant, or this grant is a new one (card PEOPLE).
            crate::tenants::hold::lock_for_count(&mut tx, ctx.tenant).await?;
        }
        let live: Option<Uuid> = sqlx::query_scalar(
            // The node, then the membership (`tenants::hold`, "The lock order of people and
            // rights").
            "select id from nodes where tenant_id = $1 and id = $2 and trashed_at is null for share",
        )
        .bind(ctx.tenant)
        .bind(grant.app_id)
        .fetch_optional(&mut *tx)
        .await?;
        if live.is_none() {
            return Err(Error::not_found("app"));
        }
        crate::sharing::postgres::caller_role(&mut tx, ctx).await?;
        if let Grantee::User { id } = &grant.grantee {
            // Lock the grantee's membership row `for share` so a concurrent `removeMember`
            // either finishes before this check or waits until after this insert and deletes
            // the grant and its tuple (backlog S-53).
            let role: Option<MemberRole> = sqlx::query_scalar(
                "select role from memberships where tenant_id = $1 and user_id = $2 for share",
            )
            .bind(ctx.tenant)
            .bind(*id)
            .fetch_optional(&mut *tx)
            .await?;
            match role {
                None => return Err(crate::sharing::rules::no_such_user()),
                Some(MemberRole::Guest) => {
                    let policy = crate::sharing::postgres::policy_of(&mut tx, ctx.tenant).await?;
                    if !policy.allow_guests {
                        return Err(crate::sharing::rules::guests_refused());
                    }
                }
                Some(_) => {}
            }
        }
        self.insert_in(tx, ctx, authz, grant).await
    }

    async fn get(&self, tenant: TenantId, app: NodeId, id: Uuid) -> Result<Option<RoleGrant>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {COLUMNS} from app_role_grants \
             where tenant_id = $1 and app_node_id = $2 and id = $3"
        )))
        .bind(tenant)
        .bind(app)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.as_ref().map(grant_row).transpose()
    }

    async fn remove(
        &self,
        ctx: &Context,
        authz: &dyn Authz,
        app: NodeId,
        id: Uuid,
    ) -> Result<Option<Written<RoleGrant>>> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "delete from app_role_grants where tenant_id = $1 and app_node_id = $2 and id = $3 \
             returning {COLUMNS}"
        )))
        .bind(ctx.tenant)
        .bind(app)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row.as_ref().map(grant_row).transpose()? else {
            tx.rollback().await?;
            return Ok(None);
        };
        let change = journal(
            &mut tx,
            ctx,
            app,
            EventType::AppRoleRevoked,
            event_data(&row),
        )
        .await?;
        let updates: Vec<RelationshipUpdate> = row
            .tuple()
            .into_iter()
            .map(RelationshipUpdate::Delete)
            .collect();
        let ob = Self::enqueue(&mut tx, ctx.tenant, &updates).await?;
        tx.commit().await?;
        self.after_commit(authz, ctx.tenant, ob).await;
        Ok(Some(Written { value: row, change }))
    }

    async fn list(
        &self,
        tenant: TenantId,
        app: NodeId,
        role: Option<&str>,
        page: PageRequest,
    ) -> Result<Page<RoleGrant>> {
        let after = page.cursor.as_ref().map(parse_grant_cursor).transpose()?;
        let limit = page.limit() as usize;
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {COLUMNS} from app_role_grants \
             where tenant_id = $1 and app_node_id = $2 \
             and ($3::text is null or role = $3) and ($4::uuid is null or id > $4) \
             order by id limit $5"
        )))
        .bind(tenant)
        .bind(app)
        .bind(role)
        .bind(after)
        .bind(limit as i64 + 1)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut items = rows.iter().map(grant_row).collect::<Result<Vec<_>>>()?;
        let next_cursor = if items.len() > limit {
            items.truncate(limit);
            items.last().map(|g| grant_cursor(g.id))
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }

    async fn counts(&self, tenant: TenantId, app: NodeId) -> Result<BTreeMap<String, u32>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "select role, count(*) from app_role_grants \
             where tenant_id = $1 and app_node_id = $2 group by role",
        )
        .bind(tenant)
        .bind(app)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows
            .into_iter()
            .map(|(r, n)| (r, n.clamp(0, i64::from(u32::MAX)) as u32))
            .collect())
    }

    async fn bind_email(
        &self,
        ctx: &Context,
        authz: &dyn Authz,
        email: &str,
        user: UserId,
    ) -> Result<usize> {
        Ok(self
            .bind_email_details(ctx, authz, email, user)
            .await?
            .count())
    }

    async fn bind_email_details(
        &self,
        ctx: &Context,
        authz: &dyn Authz,
        email: &str,
        user: UserId,
    ) -> Result<BoundRoleGrants> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        let waiting =
            crate::tenants::postgres::lock_waiting(&mut tx, ctx.tenant, email.trim(), user).await?;
        let (updates, bound) = bind_email_grants(&mut tx, ctx, &waiting.roles, user).await?;
        let ob = Self::enqueue(&mut tx, ctx.tenant, &updates).await?;
        tx.commit().await?;
        self.after_commit(authz, ctx.tenant, ob).await;
        Ok(bound)
    }

    async fn remove_user(&self, ctx: &Context, authz: &dyn Authz, user: UserId) -> Result<usize> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        let gone = delete_grants_of(&mut tx, ctx.tenant, user, None).await?;
        let updates = journal_removed(&mut tx, ctx, &gone).await?;
        let ob = Self::enqueue(&mut tx, ctx.tenant, &updates).await?;
        tx.commit().await?;
        self.after_commit(authz, ctx.tenant, ob).await;
        Ok(gone.len())
    }

    async fn remove_app(
        &self,
        tenant: TenantId,
        authz: &dyn Authz,
        app: NodeId,
        also: Vec<RelationshipUpdate>,
    ) -> Result<usize> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "delete from app_role_grants where tenant_id = $1 and app_node_id = $2 \
             returning {COLUMNS}"
        )))
        .bind(tenant)
        .bind(app)
        .fetch_all(&mut *tx)
        .await?;
        let gone = rows.iter().map(grant_row).collect::<Result<Vec<_>>>()?;
        let mut updates: Vec<RelationshipUpdate> = gone
            .iter()
            .filter_map(RoleGrant::tuple)
            .map(RelationshipUpdate::Delete)
            .collect();
        updates.extend(also);
        // SpiceDB takes at most 1,000 updates per write and the worker applies one outbox row
        // per write, so a large purge goes into several rows (all deletes: any order).
        let mut ids = Vec::new();
        for chunk in without_repeats(updates).chunks(PURGE_CHUNK) {
            ids.extend(Self::enqueue(&mut tx, tenant, chunk).await?);
        }
        tx.commit().await?;
        if !ids.is_empty() {
            outbox::apply_after_commit(&self.pool, authz, tenant, &ids).await;
        }
        Ok(gone.len())
    }
}
