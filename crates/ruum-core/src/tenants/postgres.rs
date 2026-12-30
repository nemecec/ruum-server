//! The Postgres tenant store (tables `tenants`, `journal_counters`, `memberships`,
//! `invitations`; `removeMember` and `acceptInvitation` also touch `grants`, `share_links`,
//! `share_index`, `agents`, `agent_oauth_grants` and `app_passwords` in the same transaction).

use super::rules::{
    accepted_content_role, accepted_role, apply_policy, caller_user, check_guest_agents,
    check_member_limit, check_removal, check_role_change, content_role_after,
    invitation_content_role, require_role,
};
use super::*;
use crate::actor::{PrincipalKind, require_user_actor};
use crate::authz::{ObjectRef, Relationship, RelationshipUpdate, Role, SubjectRef};
use crate::error::{ApiError, Error, ErrorCode};
use crate::identity::postgres::{
    PgArea, TENANT_COLS, audit, enqueue, insert_owner_and_root, insert_tenant, offset, page,
    tenant_from, unique_to_conflict,
};
use crate::identity::{
    check_email, check_name, email_is, holds_address, normal_email, same_email, secret,
};
use crate::journal::{EventType, NewEntry};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Clone)]
pub struct PgTenantStore {
    area: PgArea,
    /// The places of the limit locks ([`TenantStore::hold_limits`]) of this store: each hold
    /// has a connection of its own, not one of the core pool, because it stays open while its
    /// holder works on the core pool (Kimi review of PLAN-2, finding 1).
    holds: std::sync::Arc<tokio::sync::Semaphore>,
    /// The turn of each tenant for a limit lock in this process: a waiter takes its tenant's
    /// turn before a place of `holds`, so the waiters of one tenant use at most one place and
    /// never keep other tenants out (Kimi review of PLAN-2, finding 2). Entries go when no
    /// waiter or holder keeps them.
    turns: std::sync::Arc<
        std::sync::Mutex<HashMap<TenantId, std::sync::Weak<tokio::sync::Mutex<()>>>>,
    >,
}

/// The longest time a limit lock may sit idle in its transaction (Postgres
/// `idle_in_transaction_session_timeout` of the hold's connection): a holder that stalls or
/// whose network path is lost frees the tenant row after this time, not after the TCP
/// keepalive (review of PLAN-2, required change 2).
pub(crate) const LIMIT_HOLD_IDLE: std::time::Duration = std::time::Duration::from_secs(60);

/// The longest statement on the connection of a limit lock (`statement_timeout`); longer than
/// [`hold::LIMIT_LOCK_WAIT`], so the wait for the lock ends by `lock_timeout` first.
pub(crate) const LIMIT_HOLD_STATEMENT: std::time::Duration = std::time::Duration::from_secs(30);

/// The most limit locks ([`TenantStore::hold_limits`]) that one store holds at a time; more
/// wait for a place, at most [`hold::LIMIT_LOCK_WAIT`].
pub(crate) const LIMIT_LOCK_CONNECTIONS: usize = 8;

/// A held limit lock: its own connection, in a transaction that holds the tenant row
/// `for no key update`. Dropping it closes the connection, which ends the transaction and
/// frees the row.
struct PgHold {
    conn: PgConnection,
    _place: tokio::sync::OwnedSemaphorePermit,
    _turn: tokio::sync::OwnedMutexGuard<()>,
}

impl PgTenantStore {
    pub fn new(area: PgArea) -> Self {
        Self {
            area,
            holds: std::sync::Arc::new(tokio::sync::Semaphore::new(LIMIT_LOCK_CONNECTIONS)),
            turns: Default::default(),
        }
    }

    /// The turn of `tenant` for a limit lock in this process (see `turns`).
    fn turn_of(&self, tenant: TenantId) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        let mut turns = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = turns.get(&tenant).and_then(std::sync::Weak::upgrade) {
            return t;
        }
        turns.retain(|_, t| t.strong_count() > 0);
        let t = std::sync::Arc::new(tokio::sync::Mutex::new(()));
        turns.insert(tenant, std::sync::Arc::downgrade(&t));
        t
    }
}

fn member_from(r: &PgRow) -> Result<Member> {
    Ok(Member {
        tenant_id: r.try_get("tenant_id")?,
        user_id: r.try_get("user_id")?,
        email: r.try_get("email")?,
        display_name: r.try_get("display_name")?,
        role: r.try_get("role")?,
        content_role: r.try_get("content_role")?,
        joined_at: r.try_get("joined_at")?,
    })
}

const MEMBER_SELECT: &str = "select m.tenant_id, m.user_id, u.email, u.display_name, m.role, \
     m.content_role, m.joined_at from memberships m join users u on u.id = m.user_id";

fn invitation_from(r: &PgRow) -> Result<Invitation> {
    let kind: crate::actor::PrincipalKind = r.try_get("created_kind")?;
    let by: Uuid = r.try_get("created_by")?;
    let obo: Option<UserId> = r.try_get("created_obo")?;
    Ok(Invitation {
        id: r.try_get("id")?,
        tenant_id: r.try_get("tenant_id")?,
        email: r.try_get("email")?,
        role: r.try_get("role")?,
        content_role: r.try_get("content_role")?,
        invited_by: Actor {
            actor: crate::actor::PrincipalRef {
                kind,
                id: crate::ids::PrincipalId(by),
            },
            on_behalf_of: obo,
        },
        created_at: r.try_get("created_at")?,
        expires_at: r.try_get("expires_at")?,
        accepted_at: r.try_get("accepted_at")?,
    })
}

const INVITATION_COLS: &str = "id, tenant_id, email, role, content_role, created_kind, \
     created_by, created_obo, created_at, expires_at, accepted_at";

async fn role_in(conn: &mut PgConnection, t: TenantId, u: UserId) -> Result<Option<MemberRole>> {
    Ok(
        sqlx::query_scalar("select role from memberships where tenant_id = $1 and user_id = $2")
            .bind(t)
            .bind(u)
            .fetch_optional(&mut *conn)
            .await?,
    )
}

/// The role and the content role of a user in the tenant (decision 0003-1), or `None`.
async fn access_in(
    conn: &mut PgConnection,
    t: TenantId,
    u: UserId,
) -> Result<Option<relations::Access>> {
    Ok(sqlx::query_as(
        "select role, content_role from memberships where tenant_id = $1 and user_id = $2",
    )
    .bind(t)
    .bind(u)
    .fetch_optional(&mut *conn)
    .await?)
}

async fn tenant_row(conn: &mut PgConnection, t: TenantId) -> Result<Tenant> {
    let r = sqlx::query(crate::sql!(
        "select {TENANT_COLS} from tenants where id = $1"
    ))
    .bind(t)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| Error::not_found("tenant"))?;
    tenant_from(&r)
}

async fn member_count(conn: &mut PgConnection, t: TenantId) -> Result<u32> {
    let n: i64 = sqlx::query_scalar(
        "select count(*) from memberships where tenant_id = $1 and role <> 'guest'",
    )
    .bind(t)
    .fetch_one(&mut *conn)
    .await?;
    Ok(n as u32)
}

async fn owner_count(conn: &mut PgConnection, t: TenantId) -> Result<u32> {
    let n: i64 = sqlx::query_scalar(
        "select count(*) from memberships where tenant_id = $1 and role = 'owner'",
    )
    .bind(t)
    .fetch_one(&mut *conn)
    .await?;
    Ok(n as u32)
}

async fn member(conn: &mut PgConnection, t: TenantId, u: UserId) -> Result<Member> {
    let r = sqlx::query(crate::sql!(
        "{MEMBER_SELECT} where m.tenant_id = $1 and m.user_id = $2"
    ))
    .bind(t)
    .bind(u)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| Error::not_found("member"))?;
    member_from(&r)
}

fn role_from_text(s: &str) -> Result<Role> {
    serde_json::from_value(serde_json::Value::String(s.to_string()))
        .map_err(|_| Error::Internal(format!("unknown role {s}")))
}

fn node_tuple(node: Uuid, relation: &str, subject_type: &str, subject: Uuid) -> Relationship {
    Relationship {
        object: ObjectRef {
            object_type: "node".into(),
            object_id: node.to_string(),
        },
        relation: relation.to_string(),
        subject: SubjectRef {
            object: ObjectRef {
                object_type: subject_type.into(),
                object_id: subject.to_string(),
            },
            relation: None,
        },
    }
}

async fn node_revision(conn: &mut PgConnection, t: TenantId, node: Uuid) -> Result<Option<i64>> {
    Ok(
        sqlx::query_scalar("select revision from nodes where tenant_id = $1 and id = $2")
            .bind(t)
            .bind(node)
            .fetch_optional(&mut *conn)
            .await?,
    )
}

/// Ends the open invitations that `user` made in `tenant`, in the caller's transaction. Returns
/// how many. Their queued mails are dropped by the outbox, which sends only for a pending one.
async fn revoke_invitations_of(
    conn: &mut PgConnection,
    tenant: TenantId,
    user: UserId,
) -> Result<u64> {
    Ok(sqlx::query(
        "update invitations set revoked_at = now() where tenant_id = $1 \
         and coalesce(created_obo, created_by) = $2 and accepted_at is null \
         and revoked_at is null",
    )
    .bind(tenant)
    .bind(user)
    .execute(conn)
    .await?
    .rows_affected())
}

/// Ends the open invitations of `tenant` to `email`, the address of a person who leaves, in the
/// caller's transaction. Returns how many. The mail in their inbox would let them in again (card
/// PEOPLE).
async fn revoke_invitations_to(
    conn: &mut PgConnection,
    tenant: TenantId,
    email: &str,
) -> Result<u64> {
    Ok(sqlx::query(concat!(
        "update invitations set revoked_at = now() where tenant_id = $1 \
         and accepted_at is null and revoked_at is null and ",
        email_is!("email", "$2")
    ))
    .bind(tenant)
    .bind(email)
    .execute(conn)
    .await?
    .rows_affected())
}

/// Ends the open invitations of `tenant` to `email` that would give more than `new`, in the
/// caller's transaction (card INV-ROLE). Returns how many. The comparison is
/// [`rules::raises_role`] in SQL: the enums of the database have the order of the Rust ones, and
/// only a member has a content role (a check of the table); a test compares the two.
pub(super) async fn revoke_invitations_to_above(
    conn: &mut PgConnection,
    tenant: TenantId,
    email: &str,
    new: relations::Access,
) -> Result<u64> {
    Ok(sqlx::query(concat!(
        "update invitations set revoked_at = now() where tenant_id = $1 \
         and accepted_at is null and revoked_at is null and ",
        email_is!("email", "$2"),
        " and (role > $3 or (role = $3 and content_role > $4))"
    ))
    .bind(tenant)
    .bind(email)
    .bind(new.0)
    .bind(new.1)
    .execute(conn)
    .await?
    .rows_affected())
}

/// Switches a transaction that started as a system lookup to tenant `t` and `user`, so the
/// writes that follow are under the row-level security of that tenant.
pub(crate) async fn leave_system(conn: &mut PgConnection, t: TenantId, user: UserId) -> Result<()> {
    sqlx::query(
        "select set_config('ruum.system', 'off', true), set_config('ruum.tenant_id', $1, true), \
         set_config('ruum.user_id', $2, true)",
    )
    .bind(t.to_string())
    .bind(user.to_string())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The rows that wait for an address in one tenant, locked for a bind ([`lock_waiting`]): the IDs
/// of its email grants and of its email app role grants, on live nodes only.
#[derive(Debug, Default)]
pub(crate) struct Waiting {
    pub grants: Vec<Uuid>,
    pub roles: Vec<Uuid>,
}

/// Locks everything that a bind of `email` to `user` in `t` reads or changes, before the bind
/// writes its first journal entry (`hold` module docs, "The lock order of people and rights"):
/// the nodes, the person's membership, then the grants of both kinds, also those that the person
/// has already on the same nodes. Two kinds bound one after the other would wait for the second
/// kind's nodes with the journal counter in hand.
///
/// Only live nodes count, and they stay live until the commit: a purge must not miss a tuple that
/// comes meanwhile (card TREE-1). A grant on a node in the trash binds at a later sign-in, when
/// the node was restored. And only what is newer than the person's last removal ([`left_at`]).
pub(crate) async fn lock_waiting(
    conn: &mut PgConnection,
    t: TenantId,
    email: &str,
    user: UserId,
) -> Result<Waiting> {
    let live: Vec<Uuid> = sqlx::query_scalar(concat!(
        "select id from nodes where tenant_id = $1 and trashed_at is null and id in \
         (select node_id from grants where tenant_id = $1 and grantee_kind = 'email' and ",
        email_is!("grantee_email", "$2"),
        " union all select app_node_id from app_role_grants \
         where tenant_id = $1 and grantee_kind = 'email' and ",
        email_is!("grantee_email", "$2"),
        ") order by id for share"
    ))
    .bind(t)
    .bind(email)
    .fetch_all(&mut *conn)
    .await?;
    if live.is_empty() {
        return Ok(Waiting::default());
    }
    let left = left_at(conn, t, user).await?;
    // A new grant to this person by their ID holds the membership row shared until its commit.
    sqlx::query(
        "select 1 from memberships where tenant_id = $1 and user_id = $2 for no key update",
    )
    .bind(t)
    .bind(user)
    .execute(&mut *conn)
    .await?;
    let grants: Vec<(Uuid, bool)> = sqlx::query_as(concat!(
        "select id, grantee_kind = 'email' from grants \
         where tenant_id = $1 and node_id = any($3) and ((grantee_kind = 'email' \
         and ($5::timestamptz is null or created_at > $5) and ",
        email_is!("grantee_email", "$2"),
        ") or (grantee_kind = 'user' and grantee_user_id = $4)) order by id for update"
    ))
    .bind(t)
    .bind(email)
    .bind(&live)
    .bind(user)
    .bind(left)
    .fetch_all(&mut *conn)
    .await?;
    let roles: Vec<(Uuid, bool)> = sqlx::query_as(concat!(
        "select id, grantee_kind = 'email' from app_role_grants \
         where tenant_id = $1 and app_node_id = any($3) and ((grantee_kind = 'email' \
         and ($5::timestamptz is null or created_at > $5) and ",
        email_is!("grantee_email", "$2"),
        ") or (grantee_kind = 'user' and grantee_id = $4)) order by id for update"
    ))
    .bind(t)
    .bind(email)
    .bind(&live)
    .bind(user)
    .bind(left)
    .fetch_all(&mut *conn)
    .await?;
    let waiting = |rows: Vec<(Uuid, bool)>| {
        rows.into_iter()
            .filter_map(|(id, waits)| waits.then_some(id))
            .collect()
    };
    Ok(Waiting {
        grants: waiting(grants),
        roles: waiting(roles),
    })
}

/// Binds the email grants `ids` in `ctx.tenant` to `user` (an accepted invitation, or a sign-in
/// with that email as a verified email of a trusted provider), in the caller's transaction,
/// which must be in `ctx.tenant` (not a system transaction) and holds the rows
/// ([`lock_waiting`]).
///
/// Each email grant gets `grant.removed` (the email grantee); then either it becomes a grant to
/// the user (`grant.added`, same grant ID, a `share_index` row and the tuple), or, when the user
/// already has a direct grant on that node, the email grant is deleted and the user's grant is
/// raised to the higher of the two roles (`grant.updated` when it changes). Returns the tuples
/// to write and what was bound.
pub(crate) async fn bind_email_grants(
    conn: &mut PgConnection,
    ctx: &Context,
    ids: &[Uuid],
    user: UserId,
) -> Result<(Vec<RelationshipUpdate>, Bound)> {
    let t = ctx.tenant;
    let mut tuples = Vec::new();
    let rows = sqlx::query(
        "select id, node_id, role::text as role, grantee_email, created_kind, created_by \
         from grants where tenant_id = $1 and id = any($2) order by id",
    )
    .bind(t)
    .bind(ids)
    .fetch_all(&mut *conn)
    .await?;
    let mut bound = Bound::default();
    for g in &rows {
        let id: Uuid = g.try_get("id")?;
        let node: Uuid = g.try_get("node_id")?;
        let role = role_from_text(&g.try_get::<String, _>("role")?)?;
        bound.grant_ids.push(id);
        let by = crate::actor::PrincipalRef {
            kind: g.try_get("created_kind")?,
            id: crate::ids::PrincipalId(g.try_get("created_by")?),
        };
        if !bound.granted_by.contains(&by) {
            bound.granted_by.push(by);
        }
        let email: String = g.try_get("grantee_email")?;
        let revision = node_revision(conn, t, node).await?;
        let node_id = Some(crate::ids::NodeId(node));
        crate::journal::postgres::append(
            conn,
            ctx,
            NewEntry {
                node_id,
                revision,
                event: EventType::GrantRemoved,
                data: serde_json::json!({
                    "grant_id": id,
                    "grantee": { "type": "email", "email": normal_email(&email) },
                    "role": role,
                }),
            },
        )
        .await?;
        let existing = sqlx::query(
            "select id, role::text as role from grants where tenant_id = $1 and node_id = $2 \
             and grantee_kind = 'user' and grantee_user_id = $3 for update",
        )
        .bind(t)
        .bind(node)
        .bind(user)
        .fetch_optional(&mut *conn)
        .await?;
        match existing {
            Some(u) => {
                let user_grant: Uuid = u.try_get("id")?;
                let old = role_from_text(&u.try_get::<String, _>("role")?)?;
                sqlx::query("delete from grants where tenant_id = $1 and id = $2")
                    .bind(t)
                    .bind(id)
                    .execute(&mut *conn)
                    .await?;
                if role > old {
                    let text = serde_json::to_value(role)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_string))
                        .unwrap_or_default();
                    sqlx::query(
                        "update grants set role = $3::grant_role where tenant_id = $1 and id = $2",
                    )
                    .bind(t)
                    .bind(user_grant)
                    .bind(&text)
                    .execute(&mut *conn)
                    .await?;
                    sqlx::query(
                        "update share_index set role = $3::grant_role \
                         where tenant_id = $1 and grant_id = $2",
                    )
                    .bind(t)
                    .bind(user_grant)
                    .bind(&text)
                    .execute(&mut *conn)
                    .await?;
                    tuples.push(RelationshipUpdate::Delete(node_tuple(
                        node,
                        old.relation(),
                        "user",
                        user.0,
                    )));
                    tuples.push(RelationshipUpdate::Touch(node_tuple(
                        node,
                        role.relation(),
                        "user",
                        user.0,
                    )));
                    crate::journal::postgres::append(
                        conn,
                        ctx,
                        NewEntry {
                            node_id,
                            revision,
                            event: EventType::GrantUpdated,
                            data: serde_json::json!({
                                "grant_id": user_grant,
                                "grantee": { "type": "user", "id": user },
                                "old_role": old,
                                "new_role": role,
                            }),
                        },
                    )
                    .await?;
                }
            }
            None => {
                sqlx::query(
                    "update grants set grantee_kind = 'user', grantee_user_id = $3, \
                     grantee_email = null where tenant_id = $1 and id = $2",
                )
                .bind(t)
                .bind(id)
                .bind(user)
                .execute(&mut *conn)
                .await?;
                sqlx::query(
                    "insert into share_index (tenant_id, principal_kind, principal_id, node_id, \
                     grant_id, role, shared_at, shared_kind, shared_by, shared_obo) \
                     select tenant_id, 'user', $3, node_id, id, role, created_at, created_kind, \
                     created_by, created_obo from grants where tenant_id = $1 and id = $2 \
                     on conflict (tenant_id, principal_id, node_id) do nothing",
                )
                .bind(t)
                .bind(id)
                .bind(user)
                .execute(&mut *conn)
                .await?;
                tuples.push(RelationshipUpdate::Touch(node_tuple(
                    node,
                    role.relation(),
                    "user",
                    user.0,
                )));
                crate::journal::postgres::append(
                    conn,
                    ctx,
                    NewEntry {
                        node_id,
                        revision,
                        event: EventType::GrantAdded,
                        data: serde_json::json!({
                            "grant_id": id,
                            "grantee": { "type": "user", "id": user },
                            "role": role,
                        }),
                    },
                )
                .await?;
            }
        }
    }
    Ok((tuples, bound))
}

/// What [`bind_email_grants`] bound: the email grants (their IDs) and who made them.
#[derive(Clone, Debug, Default)]
pub(crate) struct Bound {
    pub grant_ids: Vec<Uuid>,
    pub granted_by: Vec<crate::actor::PrincipalRef>,
}

impl Bound {
    pub fn count(&self) -> usize {
        self.grant_ids.len()
    }
}

/// How long a bind at a sign-in waits for one lock of a tenant. A person who signs in does not
/// wait for a busy space: its grants stay email grants until the next check of the session.
const BIND_LOCK_WAIT: &str = "3s";

/// Binds the email grants and the email app role grants of `email` to `user` in every tenant
/// (decision 0003-2 (b), backlog S-44): at every sign-in with that email as a verified email of
/// a trusted provider, and at the bind check of a web session (`getMe`, `listSharedWithMe`). A
/// system lookup finds the tenants where something waits for the address; then one transaction
/// per tenant, under its row-level security. In a tenant where the user is not a member or
/// guest, the bind makes them a guest (`member.added` with `via: email_grant`), only while the
/// tenant allows guests; otherwise the tenant keeps its email grants (rule (c)). A failure in one
/// tenant is logged and does not stop the others. Returns the number of grants bound.
pub(crate) async fn bind_email_grants_on_sign_in(
    area: &PgArea,
    email: &str,
    user: UserId,
) -> Result<usize> {
    let email = email.trim();
    if email.is_empty() {
        return Ok(0);
    }
    let mut tx = area.system().await?;
    let tenants: Vec<TenantId> = sqlx::query_scalar(concat!(
        "select tenant_id from grants where grantee_kind = 'email' and ",
        email_is!("grantee_email", "$1"),
        " union select tenant_id from app_role_grants where grantee_kind = 'email' and ",
        email_is!("grantee_email", "$1")
    ))
    .bind(email)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut total = 0;
    for t in tenants {
        match without_deadlock(|| bind_in_tenant(area, t, email, user)).await {
            Ok(n) => total += n,
            Err(e) => {
                tracing::warn!(error = %e, tenant = %t, %user, "could not bind email grants");
            }
        }
    }
    Ok(total)
}

/// When `user` last left `t` or was removed ([`TenantStore::left_at`]): the time of the row that
/// each removal, and nothing else, writes to `principal_names`. Rights depend on this time: a
/// change that renames, erases or cleans these rows must keep it.
async fn left_at(
    conn: &mut PgConnection,
    t: TenantId,
    user: UserId,
) -> Result<Option<OffsetDateTime>> {
    Ok(sqlx::query_scalar(
        "select updated_at from principal_names where tenant_id = $1 and principal_id = $2",
    )
    .bind(t)
    .bind(user)
    .fetch_optional(conn)
    .await?)
}

/// Until when an invitation does not let `user` in again: the time of [`left_at`], or the later one
/// that migration 0100 found in the audit for a removal of an older release. Only invitations
/// follow the later one: a grant that waits for an address was dated by the database.
async fn invitations_until(
    conn: &mut PgConnection,
    t: TenantId,
    user: UserId,
) -> Result<Option<OffsetDateTime>> {
    Ok(sqlx::query_scalar(
        "select greatest(updated_at, invitations_until) from principal_names \
         where tenant_id = $1 and principal_id = $2",
    )
    .bind(t)
    .bind(user)
    .fetch_optional(conn)
    .await?)
}

/// The address that `user` holds now ([`holds_address`]), if any. `conn` is a transaction in a
/// tenant, which does not see the identities of its people: it is a system transaction for this
/// one query.
pub(crate) async fn address_now(conn: &mut PgConnection, user: UserId) -> Result<Option<String>> {
    sqlx::query("select set_config('ruum.system', 'on', true)")
        .execute(&mut *conn)
        .await?;
    let email = sqlx::query_scalar(concat!(
        "select u.email from users u where u.id = $1 and u.deleted_at is null and ",
        holds_address!("u")
    ))
    .bind(user)
    .fetch_optional(&mut *conn)
    .await?;
    sqlx::query("select set_config('ruum.system', 'off', true)")
        .execute(&mut *conn)
        .await?;
    Ok(email)
}

/// The person of tenant `t` who holds the address `email` now ([`holds_address`]), with their
/// role. `conn` is a system transaction.
pub(crate) async fn person_with_address(
    conn: &mut PgConnection,
    t: TenantId,
    email: &str,
) -> Result<Option<(UserId, MemberRole)>> {
    Ok(sqlx::query_as(concat!(
        "select m.user_id, m.role from memberships m join users u on u.id = m.user_id \
         where m.tenant_id = $1 and u.deleted_at is null and ",
        email_is!("u.email", "$2"),
        " and ",
        holds_address!("u"),
        " limit 1"
    ))
    .bind(t)
    .bind(email.trim())
    .fetch_optional(conn)
    .await?)
}

/// The bind of a sign-in in one tenant ([`bind_email_grants_on_sign_in`]).
async fn bind_in_tenant(area: &PgArea, t: TenantId, email: &str, user: UserId) -> Result<usize> {
    let mut tx = area.tenant(t, Some(user)).await?;
    sqlx::query("select set_config('lock_timeout', $1, true)")
        .bind(BIND_LOCK_WAIT)
        .execute(&mut *tx)
        .await?;
    // First without a lock: a grant can wait for a long time, in the trash or while the tenant
    // allows no guests, and then each check of a session comes here.
    let left = left_at(&mut tx, t, user).await?;
    let live: bool = sqlx::query_scalar(concat!(
        "select exists (select 1 from grants g join nodes n on n.tenant_id = g.tenant_id \
         and n.id = g.node_id where g.tenant_id = $1 and n.trashed_at is null \
         and ($3::timestamptz is null or g.created_at > $3) and g.grantee_kind = 'email' and ",
        email_is!("g.grantee_email", "$2"),
        ") or exists (select 1 from app_role_grants r join nodes n on n.tenant_id = r.tenant_id \
         and n.id = r.app_node_id where r.tenant_id = $1 and n.trashed_at is null \
         and ($3::timestamptz is null or r.created_at > $3) and r.grantee_kind = 'email' and ",
        email_is!("r.grantee_email", "$2"),
        ")"
    ))
    .bind(t)
    .bind(email)
    .bind(left)
    .fetch_one(&mut *tx)
    .await?;
    if !live || !may_bind(&mut tx, t, user).await?.1 {
        return Ok(0);
    }
    // The limit lock, then the role and the policy again: a removal of this person, a second
    // sign-in and a change of the policy wait, or this call sees their result (backlog S-53).
    hold::lock_for_count(&mut tx, t).await?;
    let (old, may) = may_bind(&mut tx, t, user).await?;
    if !may {
        return Ok(0);
    }
    // And the address again: the provider can have changed it since the caller read it, and what
    // was given to the address after that is for its new owner (Kimi PEOPLE-R5-1).
    if !address_now(&mut tx, user)
        .await?
        .is_some_and(|a| same_email(&a, email))
    {
        return Ok(0);
    }
    let actor = Actor::user(user);
    let ctx = Context {
        tenant: t,
        actor,
        scope: None,
        idempotency_key: None,
    };
    let waiting = lock_waiting(&mut tx, t, email, user).await?;
    let (mut tuples, bound) = bind_email_grants(&mut tx, &ctx, &waiting.grants, user).await?;
    let (role_tuples, bound_roles) =
        crate::apps::roles::postgres::bind_email_grants(&mut tx, &ctx, &waiting.roles, user)
            .await?;
    tuples.extend(role_tuples);
    let total = bound.count() + bound_roles.count();
    if total == 0 {
        return Ok(0);
    }
    if old.is_none() {
        sqlx::query(
            "insert into memberships (tenant_id, user_id, role, created_kind, created_by) \
             values ($1, $2, 'guest', 'user', $2) on conflict (tenant_id, user_id) do nothing",
        )
        .bind(t)
        .bind(user)
        .execute(&mut *tx)
        .await?;
        tuples.extend(relations::membership(
            t,
            user,
            None,
            Some((MemberRole::Guest, None)),
        ));
        let mut granted_by = bound.granted_by.clone();
        for by in &bound_roles.granted_by {
            if !granted_by.contains(by) {
                granted_by.push(*by);
            }
        }
        let mut data = serde_json::json!({
            "role": MemberRole::Guest,
            "via": "email_grant",
            "grant_ids": bound.grant_ids,
            "granted_by": granted_by,
        });
        if !bound_roles.grant_ids.is_empty() {
            data["app_role_grant_ids"] = serde_json::json!(bound_roles.grant_ids);
        }
        audit(&mut tx, t, &actor, "member.added", "member", user, data).await?;
    }
    let outbox = enqueue(&mut tx, t, &tuples).await?;
    audit(
        &mut tx,
        t,
        &actor,
        "email_grants.bound",
        "user",
        user,
        serde_json::json!({
            "email_grants_bound": bound.count(),
            "app_role_grants_bound": bound_roles.count(),
        }),
    )
    .await?;
    tx.commit().await?;
    area.apply(outbox).await?;
    Ok(total)
}

/// The role of `user` in `t`, and whether rights that wait for their address may bind: the
/// person is in the tenant, or the tenant allows guests.
async fn may_bind(
    conn: &mut PgConnection,
    t: TenantId,
    user: UserId,
) -> Result<(Option<MemberRole>, bool)> {
    let old = role_in(conn, t, user).await?;
    let may = old.is_some() || tenant_row(conn, t).await?.policy.allow_guests;
    Ok((old, may))
}

/// Runs a change of members again (3 tries) when Postgres ended it to break a deadlock (`40P01`):
/// nothing of it was stored then. During a rolling deploy `accept_invitation` of the previous
/// release locks the invitation before the limit lock, and the changes here take the two the other
/// way round (card MAIL-1). Nothing after the commit of such a change gives this error.
async fn without_deadlock<T, F>(change: impl Fn() -> F) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    let mut tries = 1;
    loop {
        match change().await {
            Err(Error::Database(sqlx::Error::Database(d)))
                if tries < 3 && d.code().as_deref() == Some("40P01") =>
            {
                tracing::info!(tries, "a change of members met a deadlock; it runs again");
                tries += 1;
            }
            done => return done,
        }
    }
}

/// One try of the changes that [`without_deadlock`] runs.
impl PgTenantStore {
    async fn update_member_once(
        &self,
        ctx: &Context,
        user: UserId,
        role: MemberRole,
        content_role: Option<Role>,
    ) -> Result<Member> {
        let caller = require_user_actor(ctx)?;
        let mut tx = self.area.ctx(ctx).await?;
        // The limit lock first, before any role is read: two changes of one membership, a
        // new member and a plan change wait for each other, so the count check below sees
        // the current roles (card PLAN-2, T-314; Kimi review of PLAN-2, finding 4).
        let plan = hold::lock_for_count(&mut tx, ctx.tenant).await?;
        let caller_role = require_role(
            role_in(&mut tx, ctx.tenant, caller).await?,
            MemberRole::Admin,
        )?;
        let (old, old_content) = access_in(&mut tx, ctx.tenant, user)
            .await?
            .ok_or_else(|| Error::not_found("member"))?;
        check_role_change(
            caller_role,
            old,
            role,
            owner_count(&mut tx, ctx.tenant).await?,
        )?;
        let content = content_role_after(old, old_content, role, content_role)?;
        if old == MemberRole::Guest && role != MemberRole::Guest {
            let members = member_count(&mut tx, ctx.tenant).await?;
            check_member_limit(tenant_limits(plan, members).members, members)?;
        }
        if old != MemberRole::Guest && role == MemberRole::Guest {
            // The person's agents move from the tenant's limit to the guest's own (T-333). The
            // limit lock is held: a registration and a re-enable wait for this change.
            let live: i64 = sqlx::query_scalar(
                "select count(*) from agents where tenant_id = $1 and owner_id = $2 \
                 and disabled_at is null",
            )
            .bind(ctx.tenant)
            .bind(user)
            .fetch_one(&mut *tx)
            .await?;
            check_guest_agents(plan, u32::try_from(live).unwrap_or(u32::MAX))?;
        }
        let mut outbox = None;
        let (old, new) = ((old, old_content), (role, content));
        if old != new {
            let lowered = rules::lowers_role(old, new);
            // Every change of the role or the content role dates the membership anew
            // (decision 0002-6 with 0003-1). A downward change also records `role_lowered_at`,
            // never before the newest open invitation in the tenant (card INV-ROLE).
            sqlx::query(
                "update memberships set role = $3, content_role = $4, updated_at = now(), \
                 role_lowered_at = case when $5 then greatest(clock_timestamp(), role_lowered_at, \
                 (select max(i.created_at) from invitations i where i.tenant_id = $1 \
                  and i.accepted_at is null and i.revoked_at is null)) else role_lowered_at end \
                 where tenant_id = $1 and user_id = $2",
            )
            .bind(ctx.tenant)
            .bind(user)
            .bind(role)
            .bind(content)
            .bind(lowered)
            .execute(&mut *tx)
            .await?;
            // A person who may no longer invite leaves no open invitation behind (card MAIL-1,
            // AUTH-3).
            let ended = if rules::ends_invitations(old.0, Some(new.0)) {
                revoke_invitations_of(&mut tx, ctx.tenant, user).await?
            } else {
                0
            };
            // A downward change ends open invitations to the person's verified address that would
            // give more than the new role (card INV-ROLE).
            let waiting_invitations = if lowered {
                match address_now(&mut tx, user).await? {
                    Some(email) => {
                        revoke_invitations_to_above(&mut tx, ctx.tenant, &email, new).await?
                    }
                    None => 0,
                }
            } else {
                0
            };
            outbox = enqueue(
                &mut tx,
                ctx.tenant,
                &relations::membership(ctx.tenant, user, Some(old), Some(new)),
            )
            .await?;
            audit(
                &mut tx,
                ctx.tenant,
                &ctx.actor,
                "member.role_changed",
                "member",
                user,
                serde_json::json!({
                    "old_role": old.0,
                    "new_role": new.0,
                    "old_content_role": old.1,
                    "new_content_role": new.1,
                    "invitations_revoked": ended,
                    "waiting_invitations_ended": waiting_invitations,
                }),
            )
            .await?;
            crate::gateway_invalidations::postgres::record_in(
                &mut tx,
                &crate::gateway_invalidations::NewInvalidation::tenant_access_changed(ctx.tenant),
            )
            .await?;
        }
        let m = member(&mut tx, ctx.tenant, user).await?;
        tx.commit().await?;
        self.area.apply(outbox).await?;
        Ok(m)
    }

    async fn remove_member_once(&self, ctx: &Context, user: UserId) -> Result<()> {
        let caller = require_user_actor(ctx)?;
        let t = ctx.tenant;
        let mut tx = self.area.ctx(ctx).await?;
        // The limit lock first, before any role is read, as in `update_member`: a role change, a
        // second removal and a new agent of this person wait, so the owner count is right and no
        // tuple of a newer role stays (card TREE-1: AUTHZ-3, AUTH-4).
        hold::lock_for_count(&mut tx, t).await?;
        let caller_role = role_in(&mut tx, t, caller)
            .await?
            .ok_or_else(|| Error::not_found("tenant"))?;
        if caller != user {
            require_role(Some(caller_role), MemberRole::Admin)?;
        }
        let (target_role, _) = access_in(&mut tx, t, user)
            .await?
            .ok_or_else(|| Error::not_found("member"))?;
        check_removal(
            caller,
            caller_role,
            user,
            target_role,
            owner_count(&mut tx, t).await?,
        )?;
        // The address that a sign-in of this person binds: the one that they hold now, under the
        // limit lock. What waits for an address of the past is for somebody else.
        let email = address_now(&mut tx, user).await?;

        let mut tuples = relations::removed(t, user);
        // Keep the name for the activity log of this tenant (decision 0003-5). It must be read
        // before the membership goes: then the user is no longer visible here. Its time is the end
        // of all that waits for an address of this person and of the invitations that they could
        // still accept (`left_at`). Under the limit lock, every grant that waits is in the tables,
        // so none is newer, also one that the previous release dated by the clock of a server that
        // is ahead. So is every open invitation, because `createInvitation` takes the limit lock too
        // (card INV-ROLE). The previous release takes none for it: one that commits later has the
        // time of the database, so it is from before this time, or it is a new one.
        sqlx::query(
            "insert into principal_names (tenant_id, principal_id, principal_kind, display_name, \
             updated_at) \
             select $1, u.id, 'user', u.display_name, greatest(clock_timestamp(), \
             (select max(created_at) from grants \
              where tenant_id = $1 and grantee_kind = 'email'), \
             (select max(created_at) from app_role_grants \
              where tenant_id = $1 and grantee_kind = 'email'), \
             (select max(created_at) from invitations where tenant_id = $1 \
              and accepted_at is null and revoked_at is null)) \
             from users u where u.id = $2 \
             on conflict (tenant_id, principal_id) do update \
             set display_name = excluded.display_name, updated_at = excluded.updated_at",
        )
        .bind(t)
        .bind(user)
        .execute(&mut *tx)
        .await?;
        sqlx::query("delete from memberships where tenant_id = $1 and user_id = $2")
            .bind(t)
            .bind(user)
            .execute(&mut *tx)
            .await?;

        // Every row goes before the first journal entry, which takes the journal counter of the
        // tenant (`hold` module docs, "The lock order of people and rights").
        //
        // Direct grants to the user (share_index rows go with them), and the grants that wait
        // for the user's verified address: one of them on a node in the trash would let the
        // person in again as a guest after a restore (card PEOPLE).
        const THEIR_GRANTS: &str = concat!(
            "tenant_id = $1 and ((grantee_kind = 'user' and grantee_user_id = $2) \
             or (grantee_kind = 'email' and ",
            email_is!("grantee_email", "$3"),
            "))"
        );
        sqlx::query(crate::sql!(
            "select 1 from grants where {THEIR_GRANTS} order by id for update"
        ))
        .bind(t)
        .bind(user)
        .bind(&email)
        .execute(&mut *tx)
        .await?;
        let grants = sqlx::query(crate::sql!(
            "delete from grants where {THEIR_GRANTS} \
             returning id, node_id, role::text as role, grantee_email"
        ))
        .bind(t)
        .bind(user)
        .bind(&email)
        .fetch_all(&mut *tx)
        .await?;
        // App role grants to the user or waiting for the address, with the `holder` tuples
        // (backlog S-43): a person who left keeps no `use` of an app through an app role (nor do
        // the user's agents, which act only for the user).
        let role_grants =
            crate::apps::roles::postgres::delete_grants_of(&mut tx, t, user, email.as_deref())
                .await?;

        // Share links the user or the user's agents made.
        let (kind, by, obo) = crate::identity::postgres::actor_cols(&ctx.actor);
        let links = sqlx::query(
            "update share_links set revoked_at = now(), revoked_kind = $3, revoked_by = $4, \
             revoked_obo = $5 where tenant_id = $1 and revoked_at is null \
             and coalesce(created_obo, created_by) = $2 returning id, node_id, role::text as role",
        )
        .bind(t)
        .bind(user)
        .bind(kind)
        .bind(by)
        .bind(obo)
        .fetch_all(&mut *tx)
        .await?;

        // The user's agents: disabled for good, OAuth grants ended.
        let agents: Vec<Uuid> = sqlx::query_scalar(
            "update agents set disabled_at = coalesce(disabled_at, now()), \
             disabled_reason = 'owner_left', updated_at = now() \
             where tenant_id = $1 and owner_id = $2 returning id",
        )
        .bind(t)
        .bind(user)
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query(
            "update agent_oauth_grants set ended_at = now(), ended_kind = $3, ended_by = $4 \
             where tenant_id = $1 and agent_id = any($2) and ended_at is null",
        )
        .bind(t)
        .bind(&agents)
        .bind(kind)
        .bind(by)
        .execute(&mut *tx)
        .await?;
        // App passwords for this tenant.
        sqlx::query(
            "update app_passwords set revoked_at = now(), revoked_kind = $3, revoked_by = $4, \
             revoked_obo = $5 where tenant_id = $1 and user_id = $2 and revoked_at is null",
        )
        .bind(t)
        .bind(user)
        .bind(kind)
        .bind(by)
        .bind(obo)
        .execute(&mut *tx)
        .await?;
        // The open invitations that the person made: with one of them they could come back, also
        // as an admin (card MAIL-1, AUTH-3).
        let invitations = revoke_invitations_of(&mut tx, t, user).await?;
        // And those that others sent to their address (card PEOPLE).
        let waiting_invitations = match &email {
            Some(email) => revoke_invitations_to(&mut tx, t, email).await?,
            None => 0,
        };

        // From here on only new rows: the journal, the outbox and the audit entry.
        let mut waiting_grants = 0;
        for g in &grants {
            let id: Uuid = g.try_get("id")?;
            let node: Uuid = g.try_get("node_id")?;
            let role = role_from_text(&g.try_get::<String, _>("role")?)?;
            let waited: Option<String> = g.try_get("grantee_email")?;
            let grantee = match waited {
                Some(email) => {
                    waiting_grants += 1;
                    serde_json::json!({ "type": "email", "email": normal_email(&email) })
                }
                None => {
                    tuples.push(RelationshipUpdate::Delete(node_tuple(
                        node,
                        role.relation(),
                        "user",
                        user.0,
                    )));
                    serde_json::json!({ "type": "user", "id": user })
                }
            };
            let revision = node_revision(&mut tx, t, node).await?;
            crate::journal::postgres::append(
                &mut tx,
                ctx,
                NewEntry {
                    node_id: Some(crate::ids::NodeId(node)),
                    revision,
                    event: EventType::GrantRemoved,
                    data: serde_json::json!({ "grant_id": id, "grantee": grantee, "role": role }),
                },
            )
            .await?;
        }
        for l in &links {
            let id: Uuid = l.try_get("id")?;
            let node: Uuid = l.try_get("node_id")?;
            let role: String = l.try_get("role")?;
            tuples.push(RelationshipUpdate::Delete(node_tuple(
                node,
                &format!(
                    "link_{}",
                    match role.as_str() {
                        "view" => "viewer",
                        "comment" => "commenter",
                        _ => "editor",
                    }
                ),
                "share_link",
                id,
            )));
            let revision = node_revision(&mut tx, t, node).await?;
            crate::journal::postgres::append(
                &mut tx,
                ctx,
                NewEntry {
                    node_id: Some(crate::ids::NodeId(node)),
                    revision,
                    event: EventType::ShareLinkRevoked,
                    data: serde_json::json!({ "share_link_id": id }),
                },
            )
            .await?;
        }
        tuples.extend(
            crate::apps::roles::postgres::journal_removed(&mut tx, ctx, &role_grants).await?,
        );
        let waiting_roles = role_grants
            .iter()
            .filter(|g| matches!(g.grantee, crate::sharing::Grantee::Email { .. }))
            .count();

        let outbox = enqueue(&mut tx, t, &tuples).await?;
        audit(
            &mut tx,
            t,
            &ctx.actor,
            "member.removed",
            "member",
            user,
            serde_json::json!({
                "role": target_role,
                "grants_removed": grants.len() - waiting_grants,
                "share_links_revoked": links.len(),
                "app_role_grants_removed": role_grants.len() - waiting_roles,
                "waiting_grants_ended": waiting_grants,
                "waiting_app_role_grants_ended": waiting_roles,
                "waiting_invitations_ended": waiting_invitations,
                "agents_disabled": agents,
                "invitations_revoked": invitations,
            }),
        )
        .await?;
        crate::gateway_invalidations::postgres::record_in(
            &mut tx,
            &crate::gateway_invalidations::NewInvalidation::tenant_access_changed(t),
        )
        .await?;
        tx.commit().await?;
        self.area.apply(outbox).await
    }

    async fn accept_invitation_once(&self, actor: &Actor, token: &str) -> Result<Member> {
        if !actor.is_user() || actor.actor.kind != PrincipalKind::User {
            return Err(Error::user_required());
        }
        let user = UserId(actor.actor.id.0);
        // The token lookup is a system lookup (the tenant is not known yet); every write after
        // it runs under the row-level security of the invitation's tenant.
        let mut tx = self.area.system().await?;
        // A token works only while its invitation is pending: revoked, expired (and accepted
        // by someone else, below) invitations end all their tokens (decision 0003-3).
        let hash = secret::sha256(token.trim());
        let t: TenantId = sqlx::query_scalar(
            "select tenant_id from invitations where id = \
             (select invitation_id from invitation_tokens where token_hash = $1) \
             and revoked_at is null and expires_at > now()",
        )
        .bind(&hash[..])
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error::not_found("invitation"))?;
        leave_system(&mut tx, t, user).await?;
        // The limit lock before the membership is read: a change of this membership, another
        // new member or a plan change waits, so the count check below sees the current role
        // (card PLAN-2, T-314; Kimi review of PLAN-2, finding 4). It also comes before the lock
        // of the invitation row: `update_member` holds the limit lock when it ends the
        // invitations of a demoted admin, and the other order is a deadlock (card MAIL-1).
        let plan = hold::lock_for_count(&mut tx, t).await?;
        // Read under both locks: the invitation may have ended during the wait.
        let r = sqlx::query(crate::sql!(
            "select {INVITATION_COLS}, accepted_by from invitations where tenant_id = $2 \
             and id = (select invitation_id from invitation_tokens where token_hash = $1) \
             and revoked_at is null and expires_at > now() for update"
        ))
        .bind(&hash[..])
        .bind(t)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error::not_found("invitation"))?;
        let inv = invitation_from(&r)?;
        let accepted_by: Option<UserId> = r.try_get("accepted_by")?;
        if inv.accepted_at.is_some() {
            if accepted_by != Some(user) {
                return Err(Error::Api(
                    ApiError::new(ErrorCode::Conflict, "the invitation was already accepted")
                        .with_hint("ask the tenant admin for a new invitation"),
                ));
            }
            let m = member(&mut tx, t, user)
                .await
                .map_err(|_| Error::not_found("invitation"))?;
            tx.commit().await?;
            return Ok(m);
        }
        // The inviter must still be allowed to invite (card MAIL-1, AUTH-3): an invitation that
        // was committed while its inviter was removed or demoted, or that a server of the
        // previous release left open, does not work. A removal that runs at the same time waits
        // for the invitation row, or this call waits for it and finds the invitation ended.
        let inviter = match inv.invited_by.effective_user() {
            Some(u) => role_in(&mut tx, t, u).await?,
            None => None,
        };
        if !rules::may_invite(inviter) {
            return Err(Error::not_found("invitation"));
        }
        // An invitation of before the person left or was removed does not let them in again. The
        // removal ends those to their address; the token works for whoever has it, so this covers
        // one to another address (card PEOPLE).
        if invitations_until(&mut tx, t, user)
            .await?
            .is_some_and(|left| inv.created_at <= left)
        {
            return Err(Error::not_found("invitation"));
        }
        let row: Option<(MemberRole, Option<Role>, Option<OffsetDateTime>)> = sqlx::query_as(
            "select role, content_role, role_lowered_at from memberships \
             where tenant_id = $1 and user_id = $2",
        )
        .bind(t)
        .bind(user)
        .fetch_optional(&mut *tx)
        .await?;
        let (current, lowered) = match row {
            Some((r, c, l)) => (Some((r, c)), l),
            None => (None, None),
        };
        // An invitation made at or before the member's last downward role change never raises
        // their role or content role (card INV-ROLE).
        if let (Some(current), Some(lowered)) = (current, lowered)
            && inv.created_at <= lowered
            && rules::raises_role(current, (inv.role, inv.content_role))
        {
            return Err(Error::not_found("invitation"));
        }
        let old = current.map(|c| c.0);
        let new = accepted_role(old, inv.role);
        let new_content = accepted_content_role(current, new, inv.content_role);
        let tenant = tenant_row(&mut tx, t).await?;
        // The policy may have changed since the invitation was sent.
        if new == MemberRole::Guest && !tenant.policy.allow_guests {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::PermissionDenied,
                    "the tenant policy does not allow guests",
                )
                .with_hint(
                    "ask the tenant admin to turn on allow_guests, or to invite you as a member",
                ),
            ));
        }
        if new != MemberRole::Guest && old.is_none_or(|o| o == MemberRole::Guest) {
            let members = member_count(&mut tx, t).await?;
            check_member_limit(tenant_limits(plan, members).members, members)?;
        }
        sqlx::query(
            "insert into memberships (tenant_id, user_id, role, content_role, created_kind, \
             created_by) values ($1, $2, $3, $4, 'user', $2) on conflict (tenant_id, user_id) \
             do update set role = excluded.role, content_role = excluded.content_role, \
             updated_at = now()",
        )
        .bind(t)
        .bind(user)
        .bind(new)
        .bind(new_content)
        .execute(&mut *tx)
        .await?;
        sqlx::query("update invitations set accepted_at = now(), accepted_by = $2 where id = $1")
            .bind(inv.id)
            .bind(user)
            .execute(&mut *tx)
            .await?;
        let mut tuples = relations::membership(t, user, current, Some((new, new_content)));
        // Email grants and email app role grants to the invitation's email become the user's.
        let ctx = Context {
            tenant: t,
            actor: *actor,
            scope: None,
            idempotency_key: None,
        };
        let waiting = lock_waiting(&mut tx, t, inv.email.trim(), user).await?;
        let (bound_tuples, bound) = bind_email_grants(&mut tx, &ctx, &waiting.grants, user).await?;
        let (role_tuples, bound_roles) =
            crate::apps::roles::postgres::bind_email_grants(&mut tx, &ctx, &waiting.roles, user)
                .await?;
        let bound = bound.count();
        tuples.extend(bound_tuples);
        tuples.extend(role_tuples);
        let outbox = enqueue(&mut tx, t, &tuples).await?;
        audit(
            &mut tx,
            t,
            actor,
            "invitation.accepted",
            "member",
            user,
            serde_json::json!({
                "role": new,
                "content_role": new_content,
                "email_grants_bound": bound,
                "app_role_grants_bound": bound_roles.count(),
            }),
        )
        .await?;
        crate::gateway_invalidations::postgres::record_in(
            &mut tx,
            &crate::gateway_invalidations::NewInvalidation::tenant_access_changed(t),
        )
        .await?;
        let m = member(&mut tx, t, user).await?;
        tx.commit().await?;
        self.area.apply(outbox).await?;
        Ok(m)
    }
}

#[async_trait]
impl TenantStore for PgTenantStore {
    async fn list_for_user(&self, user: UserId) -> Result<Vec<(Tenant, MemberRole)>> {
        let mut tx = self.area.system().await?;
        let rows = sqlx::query(
            "select t.id, t.name, t.kind, t.plan, t.region, t.root_node_id, t.settings, \
             t.created_at, m.role from memberships m join tenants t on t.id = m.tenant_id \
             where m.user_id = $1 order by m.joined_at, t.id",
        )
        .bind(user)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter()
            .map(|r| Ok((tenant_from(r)?, r.try_get("role")?)))
            .collect()
    }

    async fn create_team(&self, actor: &Actor, name: String) -> Result<Tenant> {
        if !actor.is_user() {
            return Err(Error::user_required());
        }
        let owner = UserId(actor.actor.id.0);
        let name = check_name("the tenant name", &name, 100)?;
        let mut tx = self.area.system().await?;
        let exists: bool = sqlx::query_scalar(
            "select exists (select 1 from users where id = $1 and deleted_at is null)",
        )
        .bind(owner)
        .fetch_one(&mut *tx)
        .await?;
        if !exists {
            return Err(Error::not_found("user"));
        }
        let (tenant, tuples) = insert_tenant(
            &mut tx,
            TenantId::new(),
            TenantKind::Team,
            Plan::Team,
            &name,
            owner,
        )
        .await?;
        insert_owner_and_root(&mut tx, &tenant, owner).await?;
        let outbox = enqueue(&mut tx, tenant.id, &tuples).await?;
        audit(
            &mut tx,
            tenant.id,
            actor,
            "tenant.created",
            "tenant",
            tenant.id,
            serde_json::json!({ "name": tenant.name }),
        )
        .await?;
        tx.commit().await?;
        crate::identity::idempotency::store_committed();
        self.area.apply(outbox).await?;
        Ok(tenant)
    }

    async fn get(&self, ctx: &Context) -> Result<Tenant> {
        let user = caller_user(ctx)?;
        let mut tx = self.area.ctx(ctx).await?;
        require_role(role_in(&mut tx, ctx.tenant, user).await?, MemberRole::Guest)?;
        let t = tenant_row(&mut tx, ctx.tenant).await?;
        tx.commit().await?;
        Ok(t)
    }

    async fn find(&self, tenant: TenantId) -> Result<Tenant> {
        let mut tx = self.area.system().await?;
        let t = tenant_row(&mut tx, tenant).await?;
        tx.commit().await?;
        Ok(t)
    }

    async fn list_all(&self, after: Option<TenantId>, limit: u32) -> Result<Vec<Tenant>> {
        // Spans tenants (the system flag): the platform admin console only (card ADMIN-1).
        let mut tx = self.area.system().await?;
        let rows = sqlx::query(crate::sql!(
            "select {TENANT_COLS} from tenants where ($1::uuid is null or id > $1) \
             order by id limit $2"
        ))
        .bind(after)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(tenant_from).collect()
    }

    async fn owners_of(
        &self,
        tenants: &[TenantId],
        limit: u32,
    ) -> Result<HashMap<TenantId, TenantOwners>> {
        if tenants.is_empty() {
            return Ok(HashMap::new());
        }
        // Spans tenants (the system flag): the platform admin console only (card ADMIN-2). A
        // deleted user is neither listed nor counted; the email leaves the database only when it
        // is verified.
        let ids: Vec<Uuid> = tenants.iter().map(|t| t.0).collect();
        let mut tx = self.area.system().await?;
        let rows = sqlx::query(
            "select tenant_id, user_id, display_name, email, n from ( \
                 select m.tenant_id, m.user_id, u.display_name, \
                        case when u.email_verified then u.email end as email, \
                        count(*) over (partition by m.tenant_id) as n, \
                        row_number() over (partition by m.tenant_id \
                                           order by m.joined_at, m.user_id) as rn \
                 from memberships m join users u on u.id = m.user_id \
                 where m.tenant_id = any($1) and m.role = 'owner' \
                   and u.deleted_at is null \
             ) o where rn <= $2 order by tenant_id, rn",
        )
        .bind(&ids)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut out: HashMap<TenantId, TenantOwners> = HashMap::new();
        for r in rows {
            let tenant: TenantId = r.try_get("tenant_id")?;
            let n: i64 = r.try_get("n")?;
            let e = out.entry(tenant).or_default();
            e.count = n as u32;
            e.first.push(TenantOwner {
                user_id: r.try_get("user_id")?,
                display_name: r.try_get("display_name")?,
                verified_email: r.try_get("email")?,
            });
        }
        Ok(out)
    }

    async fn update(
        &self,
        ctx: &Context,
        name: Option<String>,
        policy: Option<TenantPolicyChange>,
    ) -> Result<Tenant> {
        let user = require_user_actor(ctx)?;
        let name = name
            .map(|n| check_name("the tenant name", &n, 100))
            .transpose()?;
        let mut tx = self.area.ctx(ctx).await?;
        hold::lock_for_count(&mut tx, ctx.tenant).await?;
        require_role(role_in(&mut tx, ctx.tenant, user).await?, MemberRole::Admin)?;
        let mut t = tenant_row(&mut tx, ctx.tenant).await?;
        let mut tuples = Vec::new();
        if let Some(change) = &policy {
            let new = apply_policy(&t.policy, change)?;
            if t.kind == TenantKind::Team && new.members_can_share != t.policy.members_can_share {
                tuples = relations::members_can_share(t.id, new.members_can_share);
            }
            t.policy = new;
        }
        if let Some(n) = name {
            t.name = n;
        }
        sqlx::query(
            "update tenants set name = $2, settings = $3, updated_at = now() where id = $1",
        )
        .bind(t.id)
        .bind(&t.name)
        .bind(serde_json::to_value(&t.policy).map_err(|e| Error::Internal(e.to_string()))?)
        .execute(&mut *tx)
        .await?;
        let outbox = enqueue(&mut tx, t.id, &tuples).await?;
        audit(
            &mut tx,
            t.id,
            &ctx.actor,
            "tenant.updated",
            "tenant",
            t.id,
            serde_json::json!({ "name": t.name, "policy": t.policy }),
        )
        .await?;
        tx.commit().await?;
        crate::identity::idempotency::store_committed();
        self.area.apply(outbox).await?;
        Ok(t)
    }

    async fn role_of(&self, tenant: TenantId, user: UserId) -> Result<Option<MemberRole>> {
        let mut tx = self.area.system().await?;
        let r = role_in(&mut tx, tenant, user).await?;
        tx.commit().await?;
        Ok(r)
    }

    async fn member_count(&self, tenant: TenantId) -> Result<u32> {
        let mut tx = self.area.system().await?;
        let n = member_count(&mut tx, tenant).await?;
        tx.commit().await?;
        Ok(n.max(1))
    }

    async fn member_since(&self, tenant: TenantId, user: UserId) -> Result<Option<OffsetDateTime>> {
        let mut tx = self.area.system().await?;
        let since: Option<OffsetDateTime> = sqlx::query_scalar(
            "select updated_at from memberships \
             where tenant_id = $1 and user_id = $2 and role <> 'guest'",
        )
        .bind(tenant.0)
        .bind(user.0)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(since)
    }

    async fn manager_since(
        &self,
        tenant: TenantId,
        user: UserId,
    ) -> Result<Option<OffsetDateTime>> {
        let mut tx = self.area.system().await?;
        let since: Option<OffsetDateTime> = sqlx::query_scalar(
            "select updated_at from memberships where tenant_id = $1 and user_id = $2 \
             and (role in ('owner', 'admin') or (role = 'member' and content_role = 'manage'))",
        )
        .bind(tenant.0)
        .bind(user.0)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(since)
    }

    async fn access_of(
        &self,
        tenant: TenantId,
        user: UserId,
    ) -> Result<Option<(MemberRole, Option<Role>)>> {
        let mut tx = self.area.system().await?;
        let access = access_in(&mut tx, tenant, user).await?;
        tx.commit().await?;
        Ok(access)
    }

    async fn is_verified_member_email(&self, tenant: TenantId, email: &str) -> Result<bool> {
        let mut tx = self.area.system().await?;
        let person = person_with_address(&mut tx, tenant, email).await?;
        tx.commit().await?;
        Ok(person.is_some_and(|(_, role)| role != MemberRole::Guest))
    }

    async fn verified_person(&self, tenant: TenantId, email: &str) -> Result<Option<UserId>> {
        let mut tx = self.area.system().await?;
        let person = person_with_address(&mut tx, tenant, email).await?;
        tx.commit().await?;
        Ok(person.map(|(user, _)| user))
    }

    async fn principal_names(
        &self,
        tenant: TenantId,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, PrincipalName>> {
        let mut names = HashMap::new();
        if ids.is_empty() {
            return Ok(names);
        }
        // Under the tenant's row-level security: `users` shows only members and guests of this
        // tenant (decision 0001-3), so the lookup cannot reach another tenant's people.
        let mut tx = self.area.tenant(tenant, None).await?;
        let users = sqlx::query(
            "select u.id, u.display_name, u.email from memberships m \
             join users u on u.id = m.user_id \
             where m.tenant_id = $1 and m.user_id = any($2) and u.deleted_at is null",
        )
        .bind(tenant)
        .bind(ids)
        .fetch_all(&mut *tx)
        .await?;
        for r in &users {
            names.insert(
                r.try_get::<Uuid, _>("id")?,
                PrincipalName {
                    display_name: r.try_get("display_name")?,
                    email: Some(r.try_get("email")?),
                    owner: None,
                },
            );
        }
        let rest: Vec<Uuid> = ids
            .iter()
            .filter(|i| !names.contains_key(i))
            .copied()
            .collect();
        if !rest.is_empty() {
            let agents = sqlx::query(
                "select id, name, owner_id from agents where tenant_id = $1 and id = any($2)",
            )
            .bind(tenant)
            .bind(&rest)
            .fetch_all(&mut *tx)
            .await?;
            for r in &agents {
                names.insert(
                    r.try_get::<Uuid, _>("id")?,
                    PrincipalName {
                        display_name: r.try_get("name")?,
                        email: None,
                        owner: Some(UserId(r.try_get("owner_id")?)),
                    },
                );
            }
        }
        let rest: Vec<Uuid> = ids
            .iter()
            .filter(|i| !names.contains_key(i))
            .copied()
            .collect();
        if !rest.is_empty() {
            let gone = sqlx::query(
                "select principal_id, display_name from principal_names \
                 where tenant_id = $1 and principal_id = any($2)",
            )
            .bind(tenant)
            .bind(&rest)
            .fetch_all(&mut *tx)
            .await?;
            for r in &gone {
                names.insert(
                    r.try_get::<Uuid, _>("principal_id")?,
                    PrincipalName {
                        display_name: r.try_get("display_name")?,
                        email: None,
                        owner: None,
                    },
                );
            }
        }
        tx.commit().await?;
        Ok(names)
    }

    async fn list_members(&self, ctx: &Context, page_req: PageRequest) -> Result<Page<Member>> {
        let user = caller_user(ctx)?;
        let off = offset(&page_req)?;
        let limit = page_req.limit();
        let mut tx = self.area.ctx(ctx).await?;
        require_role(
            role_in(&mut tx, ctx.tenant, user).await?,
            MemberRole::Member,
        )?;
        let rows = sqlx::query(crate::sql!(
            "{MEMBER_SELECT} where m.tenant_id = $1 order by m.joined_at, m.user_id \
             limit $2 offset $3"
        ))
        .bind(ctx.tenant)
        .bind(i64::from(limit) + 1)
        .bind(off)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let items = rows.iter().map(member_from).collect::<Result<Vec<_>>>()?;
        Ok(page(items, off, limit))
    }

    async fn update_member(
        &self,
        ctx: &Context,
        user: UserId,
        role: MemberRole,
        content_role: Option<Role>,
    ) -> Result<Member> {
        without_deadlock(|| self.update_member_once(ctx, user, role, content_role)).await
    }

    async fn remove_member(&self, ctx: &Context, user: UserId) -> Result<()> {
        without_deadlock(|| self.remove_member_once(ctx, user)).await
    }

    async fn invite_as(
        &self,
        ctx: &Context,
        email: String,
        role: MemberRole,
        content_role: Option<Role>,
        message: Option<String>,
    ) -> Result<(Invitation, String)> {
        let caller = require_user_actor(ctx)?;
        let email = check_email(&email)?;
        if role == MemberRole::Owner {
            return Err(crate::identity::invalid(
                "an invitation has the role guest, member or admin",
            ));
        }
        let content_role = invitation_content_role(role, content_role)?;
        if message.as_ref().is_some_and(|m| m.chars().count() > 1000) {
            return Err(crate::identity::invalid(
                "the message must have at most 1000 characters",
            ));
        }
        let mut tx = self.area.ctx(ctx).await?;
        // The limit lock first: the invitation is stored before a change of a member's role, which
        // then covers it, or it begins after that change and is a new one (card INV-ROLE).
        hold::lock_for_count(&mut tx, ctx.tenant).await?;
        require_role(
            role_in(&mut tx, ctx.tenant, caller).await?,
            MemberRole::Admin,
        )?;
        let t = tenant_row(&mut tx, ctx.tenant).await?;
        if role == MemberRole::Guest && !t.policy.allow_guests {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::PermissionDenied,
                    "the tenant policy does not allow guests",
                )
                .with_hint("an admin can turn on allow_guests in the tenant policy"),
            ));
        }
        if role != MemberRole::Guest {
            let members = member_count(&mut tx, ctx.tenant).await?;
            check_member_limit(tenant_limits(t.plan, members).members, members)?;
        }
        // An expired open invitation does not block a new one. `lower` as in the unique index of
        // the open invitations (`invitations_open_email_key`).
        sqlx::query(
            "update invitations set revoked_at = now() where tenant_id = $1 \
             and lower(email) = lower($2) and accepted_at is null and revoked_at is null \
             and expires_at <= now()",
        )
        .bind(ctx.tenant)
        .bind(&email)
        .execute(&mut *tx)
        .await?;
        let token = secret::random_secret(INVITATION_PREFIX);
        let (kind, by, obo) = crate::identity::postgres::actor_cols(&ctx.actor);
        // The token returned here is stored as a hash in `invitation_tokens` and goes into no
        // mail (callers inside the server, such as the seed and the tests, use it). The mail
        // worker mints its own token when it sends (decision 0003-3). The database dates it, at the
        // insert, as it dates a removal: an accept compares the two (`left_at`). It is always later
        // than each role change and each removal that is already stored: such a time can be ahead
        // of the clock, because it covers the invitations of before the change or removal (card
        // INV-ROLE, backlog T-594). The end does not follow that time: an invitation works for
        // `INVITATION_DAYS` from now.
        let r = sqlx::query(crate::sql!(
            "insert into invitations (id, tenant_id, email, role, message, created_at, \
             created_kind, created_by, created_obo, expires_at, content_role) \
             select $1, $2, $3, $4, $5, c.at, $6, $7, $8, n.at + make_interval(days => $9), $10 \
             from (select clock_timestamp() as at) n cross join lateral \
             (select greatest(n.at, \
              (select max(m.role_lowered_at) + interval '1 microsecond' \
               from memberships m where m.tenant_id = $2), \
              (select max(greatest(p.updated_at, p.invitations_until)) + interval '1 microsecond' \
               from principal_names p where p.tenant_id = $2 and p.principal_kind = 'user')) \
              as at) c returning {INVITATION_COLS}"
        ))
        .bind(InvitationId::new())
        .bind(ctx.tenant)
        .bind(&email)
        .bind(role)
        .bind(&message)
        .bind(kind)
        .bind(by)
        .bind(obo)
        .bind(INVITATION_DAYS as i32)
        .bind(content_role)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| unique_to_conflict(e.into(), "an open invitation for this email exists"))?;
        let inv = invitation_from(&r)?;
        sqlx::query(
            "insert into invitation_tokens (tenant_id, invitation_id, token_hash) \
             values ($1, $2, $3)",
        )
        .bind(ctx.tenant)
        .bind(inv.id)
        .bind(&secret::sha256(&token)[..])
        .execute(&mut *tx)
        .await?;
        let inviter: String = sqlx::query_scalar("select display_name from users where id = $1")
            .bind(caller)
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or_default();
        audit(
            &mut tx,
            ctx.tenant,
            &ctx.actor,
            "invitation.created",
            "invitation",
            inv.id,
            serde_json::json!({
                "email": inv.email,
                "role": inv.role,
                "content_role": inv.content_role,
            }),
        )
        .await?;
        // The mail goes through the outbox, in this transaction; the worker sends it.
        crate::mailing::outbox::queue(
            &mut tx,
            ctx.tenant,
            &inv.email,
            Some(caller.0),
            &crate::mailing::outbox::Queued::Invitation {
                invitation_id: inv.id.0,
                fields: crate::mailing::InvitationFields {
                    space: t.name.clone(),
                    inviter,
                    role: inv.role,
                    expires_at: inv.expires_at,
                    message: message.clone(),
                    personal: t.kind == TenantKind::Personal,
                },
            },
        )
        .await?;
        tx.commit().await?;
        crate::mailing::outbox::wake();
        Ok((inv, token))
    }

    async fn list_invitations(
        &self,
        ctx: &Context,
        page_req: PageRequest,
    ) -> Result<Page<Invitation>> {
        let caller = require_user_actor(ctx)?;
        let off = offset(&page_req)?;
        let limit = page_req.limit();
        let mut tx = self.area.ctx(ctx).await?;
        require_role(
            role_in(&mut tx, ctx.tenant, caller).await?,
            MemberRole::Admin,
        )?;
        let rows = sqlx::query(crate::sql!(
            "select {INVITATION_COLS} from invitations where tenant_id = $1 \
             and accepted_at is null and revoked_at is null and expires_at > now() \
             order by created_at desc, id desc limit $2 offset $3"
        ))
        .bind(ctx.tenant)
        .bind(i64::from(limit) + 1)
        .bind(off)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let items = rows
            .iter()
            .map(invitation_from)
            .collect::<Result<Vec<_>>>()?;
        Ok(page(items, off, limit))
    }

    async fn revoke_invitation(&self, ctx: &Context, id: InvitationId) -> Result<()> {
        let caller = require_user_actor(ctx)?;
        let mut tx = self.area.ctx(ctx).await?;
        require_role(
            role_in(&mut tx, ctx.tenant, caller).await?,
            MemberRole::Admin,
        )?;
        let n = sqlx::query(
            "update invitations set revoked_at = now() where tenant_id = $1 and id = $2 \
             and accepted_at is null and revoked_at is null",
        )
        .bind(ctx.tenant)
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if n == 0 {
            return Err(Error::not_found("invitation"));
        }
        audit(
            &mut tx,
            ctx.tenant,
            &ctx.actor,
            "invitation.revoked",
            "invitation",
            id,
            serde_json::json!({}),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn accept_invitation(&self, actor: &Actor, token: &str) -> Result<Member> {
        without_deadlock(|| self.accept_invitation_once(actor, token)).await
    }

    async fn preview_invitation(&self, token: &str) -> Result<InvitationPreview> {
        // A system lookup, as at `accept_invitation` (the tenant is not known yet). It reads one
        // invitation and its tenant, and writes nothing.
        let mut tx = self.area.system().await?;
        let r = sqlx::query(crate::sql!(
            "select {INVITATION_COLS}, revoked_at, now() as now from invitations where id = \
             (select invitation_id from invitation_tokens where token_hash = $1)"
        ))
        .bind(&secret::sha256(token.trim())[..])
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error::not_found("invitation"))?;
        let inv = invitation_from(&r)?;
        let revoked_at: Option<OffsetDateTime> = r.try_get("revoked_at")?;
        let now: OffsetDateTime = r.try_get("now")?;
        let ended = rules::invitation_ended_at(revoked_at, inv.accepted_at, inv.expires_at, now);
        if !rules::preview_still_answers(ended, now) {
            return Err(Error::not_found("invitation"));
        }
        let state = rules::invitation_state(revoked_at, inv.accepted_at, inv.expires_at, now);
        if !rules::preview_shows_details(state) {
            return Ok(InvitationPreview {
                state,
                details: None,
            });
        }
        let tenant = tenant_row(&mut tx, inv.tenant_id).await?;
        tx.commit().await?;
        // The name as the tenant knows it, under the tenant's row-level security (C-7).
        let inviter = inv.invited_by.actor.id.0;
        let inviter_display_name = self
            .principal_names(inv.tenant_id, &[inviter])
            .await?
            .remove(&inviter)
            .map(|n| n.display_name);
        Ok(InvitationPreview {
            state,
            details: Some(InvitationDetails {
                tenant_name: tenant.name,
                tenant_kind: tenant.kind,
                inviter_display_name,
                role: inv.role,
                content_role: inv.content_role,
                expires_at: inv.expires_at,
                email_masked: rules::mask_email(&inv.email),
            }),
        })
    }

    async fn usage(&self, ctx: &Context) -> Result<Usage> {
        let user = caller_user(ctx)?;
        let mut tx = self.area.ctx(ctx).await?;
        require_role(
            role_in(&mut tx, ctx.tenant, user).await?,
            MemberRole::Member,
        )?;
        let u = usage_in(&mut tx, ctx.tenant).await?;
        tx.commit().await?;
        Ok(u)
    }

    async fn usage_of(&self, tenant: TenantId) -> Result<Usage> {
        // A system lookup of one tenant: every query of `usage_in` filters by its ID.
        let mut tx = self.area.system().await?;
        tenant_row(&mut tx, tenant).await?;
        let u = usage_in(&mut tx, tenant).await?;
        tx.commit().await?;
        Ok(u)
    }

    async fn most_guest_agents(&self, tenant: TenantId) -> Result<u32> {
        // A system lookup of one tenant, as `usage_of`: every query filters by its ID. A guest's
        // agents are those whose owner has the role `guest` (the reverse of `MEMBER_AGENT`);
        // the guest's own limit counts them per owner (`agents::guest_agent_limit`).
        let mut tx = self.area.system().await?;
        tenant_row(&mut tx, tenant).await?;
        let most: i64 = sqlx::query_scalar(
            "select coalesce(max(n), 0)::bigint from (select count(*) as n from agents a \
             where a.tenant_id = $1 and a.disabled_at is null and exists (select 1 from \
             memberships m where m.tenant_id = a.tenant_id and m.user_id = a.owner_id \
             and m.role = 'guest') group by a.owner_id) per_guest",
        )
        .bind(tenant)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(u32::try_from(most).unwrap_or(u32::MAX))
    }

    async fn hold_limits(&self, tenant: TenantId) -> Result<LimitHold> {
        use sqlx::ConnectOptions;
        // First the tenant's turn in this process (a fair queue), then a place, then a
        // connection of its own, so a waiter holds no connection of the core pool and the
        // waiters of one tenant hold at most one place (Kimi review of PLAN-2, finding 2).
        let deadline = tokio::time::Instant::now() + hold::LIMIT_LOCK_WAIT;
        let turn = tokio::time::timeout_at(deadline, self.turn_of(tenant).lock_owned())
            .await
            .map_err(|_| hold::limits_busy())?;
        let place = tokio::time::timeout_at(deadline, self.holds.clone().acquire_owned())
            .await
            .map_err(|_| hold::limits_busy())?
            .map_err(|_| Error::Internal("the limit locks are closed".into()))?;
        let mut conn =
            tokio::time::timeout_at(deadline, self.area.pool.connect_options().connect())
                .await
                .map_err(|_| hold::limits_busy())??;
        // In the tenant (row-level security on `ruum.tenant_id`): the lock and, for a plan
        // change, the update and the audit entry can reach only this tenant's rows. Postgres
        // ends a hold that stalls (`idle_in_transaction_session_timeout`) or a statement that
        // hangs (`statement_timeout`), so a lost holder frees the row (review of PLAN-2,
        // required change 2).
        sqlx::query("begin").execute(&mut conn).await?;
        let left = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .max(std::time::Duration::from_millis(1));
        sqlx::query(
            "select set_config('ruum.tenant_id', $1, true), \
             set_config('idle_in_transaction_session_timeout', $2, true), \
             set_config('statement_timeout', $3, true), set_config('lock_timeout', $4, true)",
        )
        .bind(tenant.to_string())
        .bind(format!("{}ms", LIMIT_HOLD_IDLE.as_millis()))
        .bind(format!("{}ms", LIMIT_HOLD_STATEMENT.as_millis()))
        .bind(format!("{}ms", left.as_millis()))
        .execute(&mut conn)
        .await?;
        // A blocking wait in the lock queue of the row (until the deadline): new share lockers
        // (file commits) queue behind it, so a stream of them cannot keep the hold out (review of
        // PLAN-2, note on starvation). A wait that ends is `limits_busy`; dropping the
        // connection ends the aborted transaction.
        let plan = hold::lock_for_count(&mut conn, tenant).await?;
        Ok(LimitHold::new(
            tenant,
            plan,
            Box::new(PgHold {
                conn,
                _place: place,
                _turn: turn,
            }),
        ))
    }

    async fn confirm_limits(&self, hold: &mut LimitHold) -> Result<()> {
        let tenant = hold.tenant;
        let Some(h) = hold.inner_mut::<PgHold>() else {
            return Err(Error::Internal("a limit lock of another store".into()));
        };
        // A statement on the hold's own connection: it fails when Postgres ended the session
        // (`idle_in_transaction_session_timeout`) or the transaction, and it restarts the idle
        // time (card LIMITS-3).
        match sqlx::query("select 1").execute(&mut h.conn).await {
            Ok(_) => Ok(()),
            Err(e) => {
                tracing::warn!(
                    %tenant,
                    error = %e,
                    "a limit lock ended before its holder committed"
                );
                Err(hold::limits_busy())
            }
        }
    }

    async fn version_grace(&self, tenant: TenantId) -> Result<Option<VersionGrace>> {
        let mut tx = self.area.system().await?;
        let r = sqlx::query(
            "select version_grace_until, version_grace_days, version_grace_count from tenants \
             where id = $1",
        )
        .bind(tenant)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error::not_found("tenant"))?;
        tx.commit().await?;
        Ok(VersionGrace::from_columns(
            r.try_get("version_grace_until")?,
            r.try_get("version_grace_days")?,
            r.try_get("version_grace_count")?,
        ))
    }

    async fn set_plan_audited(
        &self,
        ctx: &Context,
        hold: LimitHold,
        plan: Plan,
        grace: Option<VersionGrace>,
        entry: crate::audit::NewAuditEntry,
    ) -> Result<Tenant> {
        if hold.tenant != ctx.tenant {
            return Err(Error::Internal(
                "a plan change under the limit lock of another tenant".into(),
            ));
        }
        let expected = hold.plan;
        // The transaction of the hold: the tenant row is locked `for no key update` since the
        // caller read the plan and the counts. An error below drops the connection, which
        // ends the transaction without a change.
        let PgHold {
            conn,
            _place,
            _turn,
        } = *hold
            .into_inner::<PgHold>()
            .ok_or_else(|| Error::Internal("a limit lock of another store".into()))?;
        let mut tx = conn;
        sqlx::query("select set_config('ruum.user_id', $1, true)")
            .bind(
                ctx.actor
                    .effective_user()
                    .map(|u| u.to_string())
                    .unwrap_or_default(),
            )
            .execute(&mut tx)
            .await?;
        let now: Option<Plan> = sqlx::query_scalar("select plan from tenants where id = $1")
            .bind(ctx.tenant)
            .fetch_optional(&mut tx)
            .await?;
        match now {
            None => return Err(Error::not_found("tenant")),
            Some(p) if p != expected => return Err(plan_changed()),
            Some(_) => {}
        }
        sqlx::query("update tenants set plan = $2, updated_at = now() where id = $1")
            .bind(ctx.tenant)
            .bind(plan)
            .execute(&mut tx)
            .await?;
        if let Some(g) = grace {
            let to_i32 = |v: Option<u32>| v.map(|v| i32::try_from(v).unwrap_or(i32::MAX));
            sqlx::query(
                "update tenants set version_grace_until = $2, version_grace_days = $3, \
                 version_grace_count = $4 where id = $1",
            )
            .bind(ctx.tenant)
            .bind(g.until)
            .bind(to_i32(g.days))
            .bind(to_i32(g.count))
            .execute(&mut tx)
            .await?;
        }
        let t = tenant_row(&mut tx, ctx.tenant).await?;
        crate::audit::postgres::record_in(&mut tx, ctx, with_plans(entry, expected, plan)).await?;
        sqlx::query("commit").execute(&mut tx).await?;
        use sqlx::Connection;
        let _ = tx.close().await;
        Ok(t)
    }
}

/// The usage of `tenant` (`databases` stays `None`). `agents`: the agents counted against the
/// tenant's limit (not those of guests, `agents::guest_agent_limit`).
async fn usage_in(conn: &mut PgConnection, tenant: TenantId) -> Result<Usage> {
    let member_agent = crate::agents::postgres::MEMBER_AGENT;
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "select (select coalesce(sum(size_bytes), 0)::bigint from nodes where tenant_id = $1) \
         as storage, (select count(*) from nodes where tenant_id = $1) as nodes, \
         (select count(*) from agents a where a.tenant_id = $1 and a.disabled_at is null \
         and {member_agent}) as agents"
    )))
    .bind(tenant)
    .fetch_one(&mut *conn)
    .await?;
    let members = member_count(&mut *conn, tenant).await?;
    Ok(Usage {
        storage_bytes: r.try_get("storage")?,
        nodes: r.try_get("nodes")?,
        agents: r.try_get::<i64, _>("agents")? as u32,
        members,
        databases: None,
        apps: None,
    })
}
