//! The Postgres implementations of the identity, tenants and agents area (sqlx runtime queries).
//!
//! The stores share one [`PgArea`]: the pool, the token issuer, the mailer and, optionally, the
//! relationship engine. Every transaction sets the row-level security settings of migration 0001
//! first: `ruum.tenant_id` and `ruum.user_id` for a request in a tenant, or `ruum.system = on`
//! for the few lookups without a tenant (sign-in, key exchange, OAuth codes and refresh tokens,
//! invitation tokens, app passwords).
//!
//! Relationship tuples go to `authz_outbox` in the transaction of the change (a JSON list of
//! `RelationshipUpdate`, as the migration says). After the commit the store applies the row with
//! [`crate::authz::outbox::apply`] when it has an engine; without one, the outbox worker does it.

use super::*;
use crate::actor::{PrincipalKind, require_user_actor};
use crate::authz::{Authz, RelationshipUpdate};
use crate::identity::idempotency::{
    Begin, IdempotencyStore, KeyRef, StoredResponse, in_flight, key_reused,
};
use crate::ids::NodeId;
use crate::tenants::mail::{Mailer, MemoryMailer};
use crate::tenants::{Plan, Tenant, TenantKind, TenantPolicy};
use sqlx::postgres::{PgPool, PgRow};

/// A SQL string built with `format!` from constant column lists of this area only (never from
/// input), so it is safe to run. All values go through bind parameters.
#[macro_export]
#[doc(hidden)]
macro_rules! sql {
    ($($t:tt)*) => {
        ::sqlx::AssertSqlSafe(format!($($t)*))
    };
}
use sqlx::{PgConnection, Postgres, Row, Transaction};
use std::sync::Arc;

/// The shared parts of the Postgres stores of the area.
#[derive(Clone)]
pub struct PgArea {
    pub pool: PgPool,
    pub tokens: Arc<dyn TokenIssuer>,
    /// The relationship engine. `None` leaves the outbox rows to the outbox worker.
    pub authz: Option<Arc<dyn Authz>>,
    pub mailer: Arc<dyn Mailer>,
    /// The public URL of the web UI, for links in emails.
    pub public_url: String,
}

impl PgArea {
    /// An area with the in-memory mailer and no relationship engine (tests).
    pub fn new(pool: PgPool, tokens: Arc<dyn TokenIssuer>) -> Self {
        Self {
            pool,
            tokens,
            authz: None,
            mailer: Arc::new(MemoryMailer::default()),
            public_url: "https://ruum.localhost".into(),
        }
    }

    /// A transaction for system lookups (no tenant).
    pub(crate) async fn system(&self) -> Result<Transaction<'static, Postgres>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("select set_config('ruum.system', 'on', true)")
            .execute(&mut *tx)
            .await?;
        // On the public query route (sign-in is optional there) the lookups carry the public
        // timeouts (card PUBQ-2, T-247).
        crate::db_pool::apply_scoped_public_timeouts(&mut tx).await?;
        Ok(tx)
    }

    /// A transaction in `tenant` for `user` (the effective user of the request).
    pub(crate) async fn tenant(
        &self,
        tenant: TenantId,
        user: Option<UserId>,
    ) -> Result<Transaction<'static, Postgres>> {
        let mut tx = self.pool.begin().await?;
        crate::db_pool::apply_scoped_public_timeouts(&mut tx).await?;
        sqlx::query(
            "select set_config('ruum.tenant_id', $1, true), set_config('ruum.user_id', $2, true)",
        )
        .bind(tenant.to_string())
        .bind(user.map(|u| u.to_string()).unwrap_or_default())
        .execute(&mut *tx)
        .await?;
        Ok(tx)
    }

    /// A transaction for the context of a request.
    pub(crate) async fn ctx(&self, ctx: &Context) -> Result<Transaction<'static, Postgres>> {
        self.tenant(ctx.tenant, ctx.actor.effective_user()).await
    }

    /// Checks the root of an agent scope: a node of the tenant. A node of another tenant and an
    /// unknown ID give the same `404`. No foreign key does it since migration 0078 (card
    /// FILES-SAFE, AUTHZ-6). Call it before the write transaction: it takes a connection of its own.
    /// A folder that is purged later leaves an agent that reaches nothing.
    pub(crate) async fn check_scope_root(
        &self,
        ctx: &Context,
        node: crate::ids::NodeId,
    ) -> Result<()> {
        let mut tx = self.ctx(ctx).await?;
        let exists: bool = sqlx::query_scalar(
            "select exists (select 1 from nodes where tenant_id = $1 and id = $2)",
        )
        .bind(ctx.tenant)
        .bind(node)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        if exists {
            Ok(())
        } else {
            Err(Error::not_found("scope subtree"))
        }
    }

    /// Applies an outbox row after the commit, when the store has a relationship engine.
    ///
    /// It runs `authz::outbox::apply_after_commit`: a new transaction that sets `ruum.tenant_id`
    /// for that transaction only and holds the row locks until the engine has the changes, so the
    /// outbox worker cannot send an older row again after a newer one (a revocation is never
    /// undone by a late grant). An engine failure is recorded on the row and the worker tries
    /// again; the write itself is committed, so it is not an error of the request.
    pub(crate) async fn apply(&self, outbox: Option<(TenantId, i64)>) -> Result<()> {
        if let (Some((tenant, id)), Some(authz)) = (outbox, &self.authz) {
            crate::authz::outbox::apply_after_commit(&self.pool, authz.as_ref(), tenant, &[id])
                .await;
        }
        Ok(())
    }
}

/// The columns of an actor: kind, ID and the user it acts for.
pub(crate) fn actor_cols(a: &Actor) -> (PrincipalKind, Uuid, Option<Uuid>) {
    (a.actor.kind, a.actor.id.0, a.on_behalf_of.map(|u| u.0))
}

/// Stores relationship updates in the outbox, in the caller's transaction (the format of
/// `authz_outbox.updates`: a JSON list of `RelationshipUpdate`, as
/// `crate::authz::outbox::enqueue` writes it). Returns the row, if any.
pub(crate) async fn enqueue(
    conn: &mut PgConnection,
    tenant: TenantId,
    updates: &[RelationshipUpdate],
) -> Result<Option<(TenantId, i64)>> {
    if updates.is_empty() {
        return Ok(None);
    }
    let json = serde_json::to_value(updates).map_err(|e| Error::Internal(e.to_string()))?;
    let id: i64 = sqlx::query_scalar(
        "insert into authz_outbox (tenant_id, updates) values ($1, $2) returning id",
    )
    .bind(tenant)
    .bind(json)
    .fetch_one(&mut *conn)
    .await?;
    Ok(Some((tenant, id)))
}

/// Writes an audit entry in the caller's transaction.
pub(crate) async fn audit(
    conn: &mut PgConnection,
    tenant: TenantId,
    actor: &Actor,
    action: &str,
    target_type: &str,
    target_id: impl ToString,
    data: serde_json::Value,
) -> Result<()> {
    let (kind, id, obo) = actor_cols(actor);
    sqlx::query(
        "insert into audit (id, tenant_id, action, actor_kind, actor, on_behalf_of, target_type, \
         target_id, data) values ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant)
    .bind(action)
    .bind(kind)
    .bind(id)
    .bind(obo)
    .bind(target_type)
    .bind(target_id.to_string())
    .bind(data)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The Postgres error code of a database error.
pub(crate) fn db_code(e: &Error) -> Option<String> {
    match e {
        Error::Database(sqlx::Error::Database(d)) => d.code().map(|c| c.to_string()),
        _ => None,
    }
}

/// Maps a unique violation to `conflict`.
pub(crate) fn unique_to_conflict(e: Error, message: &str) -> Error {
    if db_code(&e).as_deref() == Some("23505") {
        Error::api(crate::error::ErrorCode::Conflict, message)
    } else {
        e
    }
}

/// The offset of a page cursor.
pub(crate) fn offset(page: &crate::paging::PageRequest) -> Result<i64> {
    match &page.cursor {
        None => Ok(0),
        Some(crate::paging::Cursor(c)) => {
            c.parse::<i64>().ok().filter(|n| *n >= 0).ok_or_else(|| {
                Error::api(
                    crate::error::ErrorCode::BadRequest,
                    "the cursor is not valid",
                )
            })
        }
    }
}

/// A page from `limit + 1` rows read at `offset`.
pub(crate) fn page<T>(mut items: Vec<T>, offset: i64, limit: u32) -> crate::paging::Page<T> {
    let more = items.len() > limit as usize;
    items.truncate(limit as usize);
    let next = offset + items.len() as i64;
    crate::paging::Page {
        items,
        next_cursor: more.then(|| crate::paging::Cursor(next.to_string())),
    }
}

pub(crate) fn user_from(r: &PgRow) -> Result<User> {
    Ok(User {
        id: r.try_get("id")?,
        home_tenant_id: r.try_get("tenant_id")?,
        email: r.try_get("email")?,
        email_verified: r.try_get("email_verified")?,
        display_name: r.try_get("display_name")?,
        avatar_url: r.try_get("avatar_url")?,
        created_at: r.try_get("created_at")?,
    })
}

pub(crate) const USER_COLS: &str =
    "id, tenant_id, email, email_verified, display_name, avatar_url, created_at";

pub(crate) const TENANT_COLS: &str =
    "id, name, kind, plan, region, root_node_id, settings, created_at";

pub(crate) fn tenant_from(r: &PgRow) -> Result<Tenant> {
    let settings: serde_json::Value = r.try_get("settings")?;
    let root: Option<NodeId> = r.try_get("root_node_id")?;
    Ok(Tenant {
        id: r.try_get("id")?,
        name: r.try_get("name")?,
        kind: r.try_get("kind")?,
        plan: r.try_get("plan")?,
        region: r.try_get("region")?,
        root_node_id: root.ok_or_else(|| Error::Internal("tenant without root".into()))?,
        policy: serde_json::from_value(settings).unwrap_or_default(),
        created_at: r.try_get("created_at")?,
    })
}

/// The name of the root folder of a tenant.
pub const ROOT_NAME: &str = "root";

/// Makes a tenant and its journal counter in the caller's transaction, and returns it with the
/// tuples of the new tenant. The root folder row follows in [`insert_owner_and_root`], after the
/// owner's user row exists (the foreign key from `tenants.root_node_id` is deferred to the
/// commit; the ones to `users` are not).
pub(crate) async fn insert_tenant(
    conn: &mut PgConnection,
    id: TenantId,
    kind: TenantKind,
    plan: Plan,
    name: &str,
    owner: UserId,
) -> Result<(Tenant, Vec<RelationshipUpdate>)> {
    let root = NodeId::new();
    let policy = TenantPolicy::default();
    let settings = serde_json::to_value(&policy).map_err(|e| Error::Internal(e.to_string()))?;
    let row = sqlx::query(crate::sql!(
        "insert into tenants (id, name, kind, plan, region, root_node_id, settings, created_kind, \
         created_by) values ($1, $2, $3, $4, 'hel1', $5, $6, 'user', $7) returning {TENANT_COLS}"
    ))
    .bind(id)
    .bind(name)
    .bind(kind)
    .bind(plan)
    .bind(root)
    .bind(settings)
    .bind(owner)
    .fetch_one(&mut *conn)
    .await?;
    let tenant = tenant_from(&row)?;
    sqlx::query("insert into journal_counters (tenant_id) values ($1)")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok((
        tenant,
        crate::tenants::relations::tenant_created(kind, id, root, owner, policy.members_can_share),
    ))
}

/// The second half of [`insert_tenant`], after the owner's user row exists: the membership and
/// the root folder.
pub(crate) async fn insert_owner_and_root(
    conn: &mut PgConnection,
    tenant: &Tenant,
    owner: UserId,
) -> Result<()> {
    sqlx::query(
        "insert into memberships (tenant_id, user_id, role, created_kind, created_by) \
         values ($1, $2, 'owner', 'user', $2)",
    )
    .bind(tenant.id)
    .bind(owner)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "insert into nodes (id, tenant_id, parent_id, name, kind, owner_id, created_kind, \
         created_by, updated_kind, updated_by) values ($1, $2, null, $3, 'folder', $4, 'user', \
         $4, 'user', $4)",
    )
    .bind(tenant.root_node_id)
    .bind(tenant.id)
    .bind(ROOT_NAME)
    .bind(owner)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The Postgres identity store.
#[derive(Clone)]
pub struct PgIdentityStore {
    area: PgArea,
}

impl PgIdentityStore {
    pub fn new(area: PgArea) -> Self {
        Self { area }
    }
    /// A new session of `user`; with `identity` (issuer, subject), the linked identity of the
    /// user that signed in (card ADMIN-1), or null when the user has no such identity.
    async fn new_session(
        &self,
        user: UserId,
        user_agent: Option<String>,
        identity: Option<(&str, &str)>,
    ) -> Result<(Session, String)> {
        let mut tx = self.area.system().await?;
        let home: TenantId =
            sqlx::query_scalar("select tenant_id from users where id = $1 and deleted_at is null")
                .bind(user)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| Error::not_found("user"))?;
        let secret_value = secret::random_secret("");
        let now = crate::now();
        let r = sqlx::query(crate::sql!(
            "insert into sessions (id, tenant_id, user_id, secret_hash, created_at, expires_at, \
             last_seen_at, user_agent, identity_id) values ($1, $2, $3, $4, $5, $6, $5, $7, \
             (select id from identities where user_id = $3 and issuer = $8 and subject = $9)) \
             returning {SESSION_COLS}"
        ))
        .bind(Uuid::now_v7())
        .bind(home)
        .bind(user)
        .bind(&secret::sha256(&secret_value)[..])
        .bind(now)
        .bind(session_expiry(now, now))
        .bind(user_agent.map(|u| u.chars().take(500).collect::<String>()))
        .bind(identity.map(|i| i.0))
        .bind(identity.map(|i| i.1))
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| {
            let err: Error = e.into();
            // The person removed the identity while this sign-in ran (card A-34).
            if db_code(&err).as_deref() == Some("23503") {
                return unauthenticated("this way to sign in was removed", "sign in again");
            }
            err
        })?;
        tx.commit().await?;
        Ok((session_from(&r)?, secret_value))
    }

    /// Counts one identity-change call in its own committed transaction (as `addGrant`, decision
    /// 0003-2), so refused calls and probes count against the per-user limit too.
    async fn count_identity_change(
        &self,
        user: UserId,
        key: &str,
        limit: i64,
        window_seconds: i64,
    ) -> Result<()> {
        let mut tx = self.area.system().await?;
        let Some(home) = sqlx::query_scalar::<_, TenantId>(
            "select tenant_id from users where id = $1 and deleted_at is null",
        )
        .bind(user)
        .fetch_optional(&mut *tx)
        .await?
        else {
            tx.commit().await?;
            return Err(Error::not_found("user"));
        };
        let count = crate::mailing::rate::hit(&mut tx, home, key, window_seconds).await?;
        tx.commit().await?;
        if count > limit {
            return Err(crate::mailing::identity_change_rate_limited());
        }
        Ok(())
    }
}

/// Locks the user row and then the live session of an identity change, in this order in every
/// change: two changes of one user follow each other, and the second one sees a session that the
/// first one ended. Returns the user, and when and with which identity the session began.
async fn lock_identity_change(
    conn: &mut PgConnection,
    user: UserId,
    session: Uuid,
) -> Result<(User, OffsetDateTime, Option<Uuid>)> {
    let row = sqlx::query(crate::sql!(
        "select {USER_COLS} from users where id = $1 and deleted_at is null for no key update"
    ))
    .bind(user)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| Error::not_found("user"))?;
    let (created_at, identity) = sqlx::query_as(crate::sql!(
        "select s.created_at, s.identity_id from sessions s where s.id = $1 and s.user_id = $2 \
         and {SESSION_LIVES} for share of s"
    ))
    .bind(session)
    .bind(user)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| unauthenticated("your session has ended", "sign in again"))?;
    Ok((user_from(&row)?, created_at, identity))
}

/// The linked identities of a user, oldest first, in the caller's transaction.
async fn identities_in(conn: &mut PgConnection, user: UserId) -> Result<Vec<Identity>> {
    let rows = sqlx::query(
        "select id, user_id, issuer, subject, email, email_verified, linked_at \
         from identities where user_id = $1 order by linked_at, id",
    )
    .bind(user)
    .fetch_all(conn)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(Identity {
                id: r.try_get("id")?,
                user_id: r.try_get("user_id")?,
                issuer: r.try_get("issuer")?,
                subject: r.try_get("subject")?,
                email: r.try_get("email")?,
                email_verified: r.try_get("email_verified")?,
                linked_at: r.try_get("linked_at")?,
            })
        })
        .collect()
}

fn session_from(r: &PgRow) -> Result<Session> {
    Ok(Session {
        id: r.try_get("id")?,
        user_id: r.try_get("user_id")?,
        created_at: r.try_get("created_at")?,
        expires_at: r.try_get("expires_at")?,
        last_seen_at: r.try_get("last_seen_at")?,
        user_agent: r.try_get("user_agent")?,
    })
}

const SESSION_COLS: &str = "id, user_id, created_at, expires_at, last_seen_at, user_agent";

/// The rule of a session `s` that lives, for every read that depends on one: not ended, used
/// lately, and before its last day ([`SESSION_MAX_DAYS`]). The last day is checked apart from
/// `expires_at`, which a server of the previous release may have moved past it (card MAIL-1,
/// AUTH-6). [`IdentityStore::session_by_secret`] has the same rule with the clock of this process.
pub(super) const SESSION_LIVES: &str = "s.ended_at is null and s.expires_at > now() \
     and s.created_at > now() - interval '90 days'";

fn app_password_from(r: &PgRow) -> Result<AppPassword> {
    Ok(AppPassword {
        id: r.try_get("id")?,
        tenant_id: r.try_get("tenant_id")?,
        name: r.try_get("name")?,
        prefix: r.try_get("prefix")?,
        created_at: r.try_get("created_at")?,
        expires_at: r.try_get("expires_at")?,
        last_used_at: r.try_get("last_used_at")?,
        revoked_at: r.try_get("revoked_at")?,
    })
}

const APP_PASSWORD_COLS: &str =
    "id, tenant_id, name, prefix, created_at, expires_at, last_used_at, revoked_at";

const USER_EMAIL_IS_1: &str = email_is!("u.email", "$1");
const HOLDS_ADDRESS_U: &str = holds_address!("u");

impl PgIdentityStore {
    /// One attempt of [`IdentityStore::upsert_from_login`]. Concurrent first sign-ins with the
    /// same identity or the same verified address can collide on a unique index; the caller
    /// retries on `23505`.
    async fn upsert_from_login_once(&self, login: &VerifiedLogin) -> Result<User> {
        let mut tx = self.area.system().await?;
        // 1. A known identity.
        if let Some(r) = sqlx::query(crate::sql!(
            "select u.id, u.tenant_id, u.email, u.email_verified, u.display_name, u.avatar_url, \
             u.created_at, i.id as identity_id, i.email as identity_email, \
             i.email_verified as identity_email_verified \
             from identities i join users u on u.id = i.user_id \
             where i.issuer = $1 and i.subject = $2 and u.deleted_at is null"
        ))
        .bind(&login.issuer)
        .bind(&login.subject)
        .fetch_optional(&mut *tx)
        .await?
        {
            let user = user_from(&r)?;
            let stored: Option<String> = r.try_get("identity_email")?;
            let stored_verified: bool = r.try_get("identity_email_verified")?;
            if changed_address(login, stored.as_deref(), stored_verified).is_some() {
                // Lock the user row before changing the identity's address so a concurrent
                // sign-in checking `holds_address!` sees the result in order.
                let alive: Option<i32> = sqlx::query_scalar(
                    "select 1 from users where id = $1 and deleted_at is null for no key update",
                )
                .bind(user.id)
                .fetch_optional(&mut *tx)
                .await?;
                if alive.is_none() {
                    return Err(Error::not_found("user"));
                }
                let identity: Uuid = r.try_get("identity_id")?;
                let (stored, stored_verified): (Option<String>, bool) = sqlx::query_as(
                    "select email, email_verified from identities where id = $1 for no key update",
                )
                .bind(identity)
                .fetch_one(&mut *tx)
                .await?;
                if let Some(email) = changed_address(login, stored.as_deref(), stored_verified) {
                    // Only the identity's own row follows the provider: `users.email` stays
                    // (backlog A-33), so no address and no grant moves silently (card MAIL-1,
                    // AUTH-1).
                    if address_moved(stored.as_deref(), email) {
                        // Read before the update: the notice goes to the addresses of until now.
                        let before = identities_in(&mut tx, user.id).await?;
                        for to in notice_addresses(&user, &before) {
                            crate::mailing::outbox::queue(
                                &mut tx,
                                user.home_tenant_id,
                                &to,
                                Some(user.id.0),
                                &crate::mailing::outbox::Queued::IdentityEmailChanged {
                                    fields: crate::mailing::IdentityEmailChangedFields {
                                        changed_at: crate::now(),
                                    },
                                },
                            )
                            .await?;
                        }
                    }
                    sqlx::query(
                        "update identities set email = $2, email_verified = $3 where id = $1",
                    )
                    .bind(identity)
                    .bind(email)
                    .bind(login.email_verified)
                    .execute(&mut *tx)
                    .await?;
                    audit(
                        &mut tx,
                        user.home_tenant_id,
                        &Actor::user(user.id),
                        IDENTITY_EMAIL_CHANGED,
                        "identity",
                        identity,
                        serde_json::json!({ "email_verified": login.email_verified }),
                    )
                    .await?;
                }
            }
            tx.commit().await?;
            return Ok(user);
        }
        let email = login.email.clone().unwrap_or_default();
        // Whether a verified user row has this address, or one that the unique index takes for it. Read
        // before the lookup below: a holder who appears after this is either found there, or the
        // insert of a verified row meets the unique index and the sign-in starts again.
        let taken: bool = sqlx::query_scalar(
            "select exists (select 1 from users where lower(email) = lower($1) \
             and email_verified and deleted_at is null)",
        )
        .bind(&email)
        .fetch_one(&mut *tx)
        .await?;
        // 2. A verified email of a trusted provider links to the user who holds that address now.
        // Lock the candidate user row first, then check `holds_address!` in a second statement so
        // `READ COMMITTED` reads a fresh snapshot of `identities` after any concurrent update.
        let linked = if login.email_verified && !email.is_empty() {
            let candidate = sqlx::query(crate::sql!(
                "select {USER_COLS} from users u where {USER_EMAIL_IS_1} \
                 and u.email_verified and u.deleted_at is null for no key update"
            ))
            .bind(&email)
            .fetch_optional(&mut *tx)
            .await?
            .map(|r| user_from(&r))
            .transpose()?;
            match candidate {
                Some(u) => {
                    let held: bool = sqlx::query_scalar(crate::sql!(
                        "select exists (select 1 from users u where u.id = $1 \
                         and u.deleted_at is null and {HOLDS_ADDRESS_U})"
                    ))
                    .bind(u.id)
                    .fetch_one(&mut *tx)
                    .await?;
                    // The person removed this identity: it does not come back by itself (card
                    // A-34).
                    let removed: bool = sqlx::query_scalar(
                        "select exists (select 1 from removed_identities where user_id = $1 \
                         and issuer = $2 and subject_hash = $3)",
                    )
                    .bind(u.id)
                    .bind(&login.issuer)
                    .bind(&secret::sha256(&login.subject)[..])
                    .fetch_one(&mut *tx)
                    .await?;
                    (held && !removed).then_some(u)
                }
                None => None,
            }
        } else {
            None
        };
        let mut outbox = None;
        let identity = Uuid::now_v7();
        let linking = linked.is_some();
        let user = match linked {
            Some(u) => {
                // Never a silent link (card MAIL-1, AUTH-1): the audit entry and the notice are
                // in the transaction of the link.
                let before = identities_in(&mut tx, u.id).await?;
                audit(
                    &mut tx,
                    u.home_tenant_id,
                    &Actor::user(u.id),
                    IDENTITY_LINKED,
                    "identity",
                    identity,
                    serde_json::json!({ "issuer": login.issuer, "by": "verified_email" }),
                )
                .await?;
                for to in notice_addresses(&u, &before) {
                    crate::mailing::outbox::queue(
                        &mut tx,
                        u.home_tenant_id,
                        &to,
                        Some(u.id.0),
                        &crate::mailing::outbox::Queued::IdentityLinked {
                            fields: crate::mailing::IdentityLinkedFields {
                                account_email: u.email.clone(),
                                linked_at: crate::now(),
                                explicit: false,
                            },
                        },
                    )
                    .await?;
                }
                u
            }
            None => {
                let uid = UserId::new();
                let display = login
                    .name
                    .clone()
                    .filter(|n| !n.trim().is_empty())
                    .map(|n| n.chars().take(100).collect())
                    .unwrap_or_else(|| memory::default_display_name(&email));
                let verified = login.email_verified && !taken;
                let tid = TenantId::new();
                let (tenant, tuples) = insert_tenant(
                    &mut tx,
                    tid,
                    TenantKind::Personal,
                    Plan::Free,
                    &memory::personal_tenant_name(&display),
                    uid,
                )
                .await?;
                let r = sqlx::query(crate::sql!(
                    "insert into users (id, tenant_id, email, email_verified, display_name) \
                     values ($1, $2, $3, $4, $5) returning {USER_COLS}"
                ))
                .bind(uid)
                .bind(tid)
                .bind(&email)
                .bind(verified)
                .bind(&display)
                .fetch_one(&mut *tx)
                .await?;
                insert_owner_and_root(&mut tx, &tenant, uid).await?;
                outbox = enqueue(&mut tx, tid, &tuples).await?;
                user_from(&r)?
            }
        };
        sqlx::query(
            "insert into identities (id, tenant_id, user_id, issuer, subject, email, \
             email_verified) values ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(identity)
        .bind(user.home_tenant_id)
        .bind(user.id)
        .bind(&login.issuer)
        .bind(&login.subject)
        .bind(&login.email)
        .bind(login.email_verified)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        if linking {
            crate::mailing::outbox::wake();
        }
        self.area.apply(outbox).await?;
        // Email grants to a verified email of a trusted provider bind to the user. A failure
        // here does not fail the sign-in; the grants stay email grants.
        if user.email_verified
            && login.email_verified
            && user.email.eq_ignore_ascii_case(&email)
            && let Err(e) = crate::tenants::postgres::bind_email_grants_on_sign_in(
                &self.area,
                &user.email,
                user.id,
            )
            .await
        {
            tracing::warn!(error = %e, user = %user.id, "could not bind email grants");
        }
        Ok(user)
    }
}

#[async_trait]
impl IdentityStore for PgIdentityStore {
    async fn upsert_from_login(&self, login: &VerifiedLogin) -> Result<User> {
        let login = checked_login(login);
        let mut attempt = 0;
        loop {
            match self.upsert_from_login_once(&login).await {
                Ok(user) => return Ok(user),
                Err(e) if attempt < 2 && db_code(&e).as_deref() == Some("23505") => {
                    attempt += 1;
                }
                Err(e) => return Err(e),
            }
        }
    }

    async fn get_user(&self, id: UserId) -> Result<User> {
        let mut tx = self.area.system().await?;
        let r = sqlx::query(crate::sql!(
            "select {USER_COLS} from users where id = $1 and deleted_at is null"
        ))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error::not_found("user"))?;
        tx.commit().await?;
        user_from(&r)
    }

    async fn preferences_of(&self, user: UserId) -> Result<UserPreferences> {
        let mut tx = self.area.system().await?;
        let locale: Option<Option<String>> =
            sqlx::query_scalar("select locale from users where id = $1 and deleted_at is null")
                .bind(user)
                .fetch_optional(&mut *tx)
                .await?;
        tx.commit().await?;
        let locale = locale.ok_or_else(|| Error::not_found("user"))?;
        Ok(UserPreferences { locale })
    }

    async fn set_locale(&self, user: UserId, locale: Option<String>) -> Result<UserPreferences> {
        let mut tx = self.area.system().await?;
        let stored: Option<Option<String>> = sqlx::query_scalar(
            "update users set locale = $2, updated_at = now() \
             where id = $1 and deleted_at is null returning locale",
        )
        .bind(user)
        .bind(&locale)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let locale = stored.ok_or_else(|| Error::not_found("user"))?;
        Ok(UserPreferences { locale })
    }

    async fn find_verified_email(&self, email: &str) -> Result<Option<User>> {
        let mut tx = self.area.system().await?;
        let r = sqlx::query(crate::sql!(
            "select {USER_COLS} from users u where {USER_EMAIL_IS_1} \
             and u.deleted_at is null and {HOLDS_ADDRESS_U}"
        ))
        .bind(email.trim())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        r.map(|r| user_from(&r)).transpose()
    }

    async fn identities_of(&self, user: UserId) -> Result<Vec<Identity>> {
        let mut tx = self.area.system().await?;
        let identities = identities_in(&mut tx, user).await?;
        tx.commit().await?;
        Ok(identities)
    }

    async fn create_session(
        &self,
        user: UserId,
        user_agent: Option<String>,
    ) -> Result<(Session, String)> {
        self.new_session(user, user_agent, None).await
    }

    async fn create_session_signed_in(
        &self,
        user: UserId,
        user_agent: Option<String>,
        issuer: &str,
        subject: &str,
    ) -> Result<(Session, String)> {
        self.new_session(user, user_agent, Some((issuer, subject)))
            .await
    }

    async fn session_identity(&self, session: Uuid) -> Result<Option<(Identity, OffsetDateTime)>> {
        let mut tx = self.area.system().await?;
        // Both rows belong to the same user: the session's user must still own the identity.
        let r = sqlx::query(crate::sql!(
            "select i.id, i.user_id, i.issuer, i.subject, i.email, i.email_verified, i.linked_at, \
             s.created_at as signed_in_at \
             from sessions s join identities i on i.id = s.identity_id and i.user_id = s.user_id \
             where s.id = $1 and {SESSION_LIVES}"
        ))
        .bind(session)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        r.map(|r| {
            Ok((
                Identity {
                    id: r.try_get("id")?,
                    user_id: r.try_get("user_id")?,
                    issuer: r.try_get("issuer")?,
                    subject: r.try_get("subject")?,
                    email: r.try_get("email")?,
                    email_verified: r.try_get("email_verified")?,
                    linked_at: r.try_get("linked_at")?,
                },
                r.try_get("signed_in_at")?,
            ))
        })
        .transpose()
    }

    async fn session_created_at(
        &self,
        user: UserId,
        session: Uuid,
    ) -> Result<Option<OffsetDateTime>> {
        let mut tx = self.area.system().await?;
        let created_at: Option<OffsetDateTime> = sqlx::query_scalar(crate::sql!(
            "select s.created_at from sessions s where s.id = $1 and s.user_id = $2 \
             and {SESSION_LIVES}"
        ))
        .bind(session)
        .bind(user)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(created_at)
    }

    async fn create_identity_link_flow(&self, flow: NewIdentityLinkFlow) -> Result<()> {
        self.count_identity_change(
            flow.user,
            &crate::mailing::identity_link_user_key(flow.user.0),
            crate::mailing::IDENTITY_LINK_PER_USER,
            crate::mailing::IDENTITY_CHANGE_WINDOW_SECONDS,
        )
        .await?;
        let mut tx = self.area.system().await?;
        let row: Option<(TenantId, OffsetDateTime)> = sqlx::query_as(crate::sql!(
            "select u.tenant_id, s.created_at from sessions s \
             join users u on u.id = s.user_id \
             where s.id = $1 and s.user_id = $2 and u.deleted_at is null and {SESSION_LIVES}"
        ))
        .bind(flow.session)
        .bind(flow.user)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((home, created_at)) = row else {
            tx.commit().await?;
            return Err(unauthenticated("your session has ended", "sign in again"));
        };
        if !is_fresh_sign_in(created_at, crate::now()) {
            tx.commit().await?;
            return Err(fresh_sign_in_required());
        }
        sqlx::query("delete from identity_link_flows where user_id = $1 and expires_at < now()")
            .bind(flow.user)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "insert into identity_link_flows (state_hash, tenant_id, user_id, session_id, \
             expires_at) values ($1, $2, $3, $4, now() + make_interval(secs => $5))",
        )
        .bind(&secret::sha256(&flow.state)[..])
        .bind(home)
        .bind(flow.user)
        .bind(flow.session)
        .bind(flow.ttl_seconds as f64)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn consume_identity_link_flow(
        &self,
        user: UserId,
        session: Uuid,
        state: &str,
    ) -> Result<bool> {
        let mut tx = self.area.system().await?;
        let spent = sqlx::query(crate::sql!(
            "update identity_link_flows f set used_at = now() \
             where f.state_hash = $1 and f.user_id = $2 and f.session_id = $3 \
               and f.used_at is null and f.expires_at > now() \
               and exists (select 1 from sessions s \
                   where s.id = f.session_id and s.user_id = f.user_id and {SESSION_LIVES})"
        ))
        .bind(&secret::sha256(state)[..])
        .bind(user)
        .bind(session)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        tx.commit().await?;
        Ok(spent)
    }

    async fn link_identity(
        &self,
        user: UserId,
        session: Uuid,
        login: &VerifiedLogin,
        client: &crate::audit::events::ClientInfo,
    ) -> Result<LinkIdentityOutcome> {
        let login = &checked_login(login);
        let now = crate::now();
        let mut tx = self.area.system().await?;
        // The session that started the link still lives, also next to a sign-out.
        let (user_row, _, _) = lock_identity_change(&mut tx, user, session).await?;
        if let Some(existing) = sqlx::query(
            "select id, user_id, issuer, subject, email, email_verified, linked_at \
             from identities where issuer = $1 and subject = $2",
        )
        .bind(&login.issuer)
        .bind(&login.subject)
        .fetch_optional(&mut *tx)
        .await?
        {
            let existing = Identity {
                id: existing.try_get("id")?,
                user_id: existing.try_get("user_id")?,
                issuer: existing.try_get("issuer")?,
                subject: existing.try_get("subject")?,
                email: existing.try_get("email")?,
                email_verified: existing.try_get("email_verified")?,
                linked_at: existing.try_get("linked_at")?,
            };
            tx.commit().await?;
            if existing.user_id == user {
                return Ok(LinkIdentityOutcome::AlreadyMine(existing));
            }
            return Err(identity_belongs_to_another_account());
        }
        let before = identities_in(&mut tx, user).await?;
        let id = Uuid::now_v7();
        let inserted = sqlx::query(
            "insert into identities (id, tenant_id, user_id, issuer, subject, email, \
             email_verified, linked_at) values ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(id)
        .bind(user_row.home_tenant_id)
        .bind(user)
        .bind(&login.issuer)
        .bind(&login.subject)
        .bind(&login.email)
        .bind(login.email_verified)
        .bind(now)
        .execute(&mut *tx)
        .await;
        if let Err(e) = inserted {
            let err: Error = e.into();
            // A first sign-in with it made another account meanwhile.
            if db_code(&err).as_deref() == Some("23505") {
                return Err(identity_belongs_to_another_account());
            }
            return Err(err);
        }
        sqlx::query(
            "delete from removed_identities where user_id = $1 and issuer = $2 \
             and subject_hash = $3",
        )
        .bind(user)
        .bind(&login.issuer)
        .bind(&secret::sha256(&login.subject)[..])
        .execute(&mut *tx)
        .await?;
        let audit_ctx = Context {
            tenant: user_row.home_tenant_id,
            actor: Actor::user(user),
            scope: None,
            idempotency_key: None,
        };
        let entry = crate::audit::NewAuditEntry::new(IDENTITY_LINKED)
            .target("identity", id)
            .client(client.ip.clone(), client.user_agent.clone())
            .data(serde_json::json!({
                "issuer": login.issuer,
                "by": "explicit_link",
                "email_verified": login.email_verified,
            }));
        crate::audit::postgres::record_in(&mut tx, &audit_ctx, entry).await?;
        // Only the addresses from before the link: whoever adds an identity cannot hide it.
        let recipients = notice_addresses(&user_row, &before);
        for to in &recipients {
            crate::mailing::outbox::queue(
                &mut tx,
                user_row.home_tenant_id,
                to,
                Some(user.0),
                &crate::mailing::outbox::Queued::IdentityLinked {
                    fields: crate::mailing::IdentityLinkedFields {
                        account_email: user_row.email.clone(),
                        linked_at: now,
                        explicit: true,
                    },
                },
            )
            .await?;
        }
        tx.commit().await?;
        if !recipients.is_empty() {
            crate::mailing::outbox::wake();
        }
        Ok(LinkIdentityOutcome::Linked(Identity {
            id,
            user_id: user,
            issuer: login.issuer.clone(),
            subject: login.subject.clone(),
            email: login.email.clone(),
            email_verified: login.email_verified,
            linked_at: now,
        }))
    }

    async fn remove_identity(
        &self,
        user: UserId,
        session: Uuid,
        identity_id: Uuid,
        client: &crate::audit::events::ClientInfo,
    ) -> Result<()> {
        refuse_old_session(self, user, session).await?;
        self.count_identity_change(
            user,
            &crate::mailing::identity_remove_user_key(user.0),
            crate::mailing::IDENTITY_REMOVE_PER_USER,
            crate::mailing::IDENTITY_CHANGE_WINDOW_SECONDS,
        )
        .await?;
        let now = crate::now();
        let mut tx = self.area.system().await?;
        let (user_row, created_at, session_identity) =
            lock_identity_change(&mut tx, user, session).await?;
        if !is_fresh_sign_in(created_at, now) {
            return Err(fresh_sign_in_required());
        }
        let before = identities_in(&mut tx, user).await?;
        let Some(removed) = before.iter().find(|i| i.id == identity_id) else {
            return Err(Error::not_found("identity"));
        };
        if before.len() <= 1 {
            return Err(last_identity_error());
        }
        let others = || before.iter().filter(|i| i.id != identity_id);
        if !others().any(|i| works_now(i, session_identity, now)) {
            return Err(other_sign_in_required());
        }
        // A sign-in with this identity holds a key lock on its row while it writes its session. So
        // after this lock, the next statement sees that session, or the sign-in finds no identity.
        sqlx::query("select 1 from identities where id = $1 for update")
            .bind(identity_id)
            .execute(&mut *tx)
            .await?;
        // A session without an identity can be one that began with it: the previous release and an
        // earlier removal leave none.
        let ended: Vec<Uuid> = sqlx::query_scalar(
            "update sessions set ended_at = now() where user_id = $1 and id <> $2 \
             and ended_at is null and (identity_id = $3 or identity_id is null) returning id",
        )
        .bind(user)
        .bind(session)
        .bind(identity_id)
        .fetch_all(&mut *tx)
        .await?;
        for id in &ended {
            crate::gateway_invalidations::postgres::record_sign_out(&mut tx, *id).await?;
        }
        // The session that asks goes on, without an identity (`on delete set null`).
        sqlx::query("delete from identities where id = $1 and user_id = $2")
            .bind(identity_id)
            .bind(user)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "insert into removed_identities (tenant_id, user_id, issuer, subject_hash) \
             values ($1, $2, $3, $4) on conflict do nothing",
        )
        .bind(user_row.home_tenant_id)
        .bind(user)
        .bind(&removed.issuer)
        .bind(&secret::sha256(&removed.subject)[..])
        .execute(&mut *tx)
        .await?;
        let audit_ctx = Context {
            tenant: user_row.home_tenant_id,
            actor: Actor::user(user),
            scope: None,
            idempotency_key: None,
        };
        let entry = crate::audit::NewAuditEntry::new(IDENTITY_REMOVED)
            .target("identity", identity_id)
            .client(client.ip.clone(), client.user_agent.clone())
            .data(serde_json::json!({
                "issuer": removed.issuer,
                "sessions_ended": ended.len(),
            }));
        crate::audit::postgres::record_in(&mut tx, &audit_ctx, entry).await?;
        let recipients = notice_addresses(&user_row, &before);
        for to in &recipients {
            crate::mailing::outbox::queue(
                &mut tx,
                user_row.home_tenant_id,
                to,
                Some(user.0),
                &crate::mailing::outbox::Queued::IdentityRemoved {
                    fields: crate::mailing::IdentityRemovedFields { removed_at: now },
                },
            )
            .await?;
        }
        tx.commit().await?;
        if !recipients.is_empty() {
            crate::mailing::outbox::wake();
        }
        Ok(())
    }

    async fn session_by_secret(&self, secret_value: &str) -> Result<Session> {
        let mut tx = self.area.system().await?;
        let now = crate::now();
        let r = sqlx::query(crate::sql!(
            "select {SESSION_COLS} from sessions where secret_hash = $1 and ended_at is null \
             and expires_at > $2 and created_at > $3"
        ))
        .bind(&secret::sha256(secret_value)[..])
        .bind(now)
        // The absolute end, also for a row whose `expires_at` a server of the previous release
        // moved past it (card MAIL-1, AUTH-6).
        .bind(now - time::Duration::days(SESSION_MAX_DAYS))
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error::not_found("session"))?;
        let mut s = session_from(&r)?;
        if now - s.last_seen_at >= time::Duration::seconds(SESSION_TOUCH_SECONDS) {
            s.last_seen_at = now;
            s.expires_at = session_expiry(s.created_at, now);
            sqlx::query("update sessions set last_seen_at = $2, expires_at = $3 where id = $1")
                .bind(s.id)
                .bind(s.last_seen_at)
                .bind(s.expires_at)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(s)
    }

    async fn sessions_of(&self, user: UserId) -> Result<Vec<Session>> {
        let mut tx = self.area.system().await?;
        let rows = sqlx::query(crate::sql!(
            "select {SESSION_COLS} from sessions s where s.user_id = $1 and {SESSION_LIVES} \
             order by created_at desc, id desc"
        ))
        .bind(user)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(session_from).collect()
    }

    async fn end_session(&self, user: UserId, id: Uuid) -> Result<()> {
        let mut tx = self.area.system().await?;
        let n = sqlx::query(
            "update sessions set ended_at = now() where id = $1 and user_id = $2 \
             and ended_at is null",
        )
        .bind(id)
        .bind(user)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if n > 0 {
            crate::gateway_invalidations::postgres::record_sign_out(&mut tx, id).await?;
        }
        tx.commit().await?;
        if n == 0 {
            return Err(Error::not_found("session"));
        }
        Ok(())
    }

    async fn create_app_code(&self, code: app_sign_in::NewAppCode) -> Result<String> {
        let b = code.binding;
        let secret_value = secret::random_secret("");
        let mut tx = self.area.system().await?;
        let live: Option<Uuid> = sqlx::query_scalar(crate::sql!(
            "select s.id from sessions s where s.id = $1 and s.user_id = $2 and {SESSION_LIVES}"
        ))
        .bind(code.platform_session)
        .bind(code.user)
        .fetch_optional(&mut *tx)
        .await?;
        if live.is_none() {
            return Err(Error::not_found("session"));
        }
        sqlx::query("delete from app_sign_in_codes where tenant_id = $1 and expires_at < now()")
            .bind(b.tenant_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "insert into app_sign_in_codes (tenant_id, code_hash, user_id, platform_session_id, \
             app_node_id, environment, deployment_id, state_hash, expires_at) \
             values ($1, $2, $3, $4, $5, $6::app_environment, $7, $8, \
             now() + make_interval(secs => $9))",
        )
        .bind(b.tenant_id)
        .bind(&secret::sha256(&secret_value)[..])
        .bind(code.user)
        .bind(code.platform_session)
        .bind(b.app_id)
        .bind(b.environment.as_str())
        .bind(b.deployment_id)
        .bind(&app_sign_in::state_hash(&code.state)[..])
        .bind(app_sign_in::APP_CODE_SECONDS as f64)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(secret_value)
    }

    async fn redeem_app_code(
        &self,
        binding: &app_sign_in::AppBinding,
        code: &str,
        state: &str,
    ) -> Result<Option<(app_sign_in::AppSession, String)>> {
        let mut tx = self.area.system().await?;
        // A code is spent by the first try, also a refused one; the row lock serialises two
        // tries of the same code.
        let row = sqlx::query(
            "update app_sign_in_codes set used_at = now() \
             where tenant_id = $1 and code_hash = $2 and used_at is null \
             returning user_id, platform_session_id, app_node_id, environment::text as env, \
             deployment_id, state_hash, expires_at > now() as fresh",
        )
        .bind(binding.tenant_id)
        .bind(&secret::sha256(code)[..])
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(None);
        };
        let user: UserId = row.try_get("user_id")?;
        let platform_session: Uuid = row.try_get("platform_session_id")?;
        let app: NodeId = row.try_get("app_node_id")?;
        let env: String = row.try_get("env")?;
        let deployment: Option<Uuid> = row.try_get("deployment_id")?;
        let stored_state: Vec<u8> = row.try_get("state_hash")?;
        let fresh: bool = row.try_get("fresh")?;
        let same = app == binding.app_id
            && app_sign_in::AppEnv::parse(&env) == Some(binding.environment)
            && deployment == binding.deployment_id
            && secret::constant_time_eq(&stored_state, &app_sign_in::state_hash(state));
        // The lock puts this and a sign-out in one order: the sign-out finds the new app session
        // and tells the gateways, or this waits for it and finds no session (card GW-FEED).
        let live: Option<Uuid> = sqlx::query_scalar(crate::sql!(
            "select s.id from sessions s where s.id = $1 and s.user_id = $2 and {SESSION_LIVES} \
             for share of s"
        ))
        .bind(platform_session)
        .bind(user)
        .fetch_optional(&mut *tx)
        .await?;
        if !fresh || !same || live.is_none() {
            tx.commit().await?;
            return Ok(None);
        }
        let secret_value = secret::random_secret("");
        let id = Uuid::now_v7();
        let r = sqlx::query(
            "insert into app_sessions (tenant_id, id, secret_hash, user_id, platform_session_id, \
             app_node_id, environment, deployment_id, expires_at) \
             values ($1, $2, $3, $4, $5, $6, $7::app_environment, $8, \
             now() + make_interval(hours => $9)) returning created_at, expires_at",
        )
        .bind(binding.tenant_id)
        .bind(id)
        .bind(&secret::sha256(&secret_value)[..])
        .bind(user)
        .bind(platform_session)
        .bind(binding.app_id)
        .bind(binding.environment.as_str())
        .bind(binding.deployment_id)
        .bind(app_sign_in::APP_SESSION_HOURS as i32)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some((
            app_sign_in::AppSession {
                id,
                binding: *binding,
                user_id: user,
                platform_session_id: platform_session,
                created_at: r.try_get("created_at")?,
                expires_at: r.try_get("expires_at")?,
            },
            secret_value,
        )))
    }

    async fn app_session(
        &self,
        tenant: TenantId,
        secret_value: &str,
    ) -> Result<Option<app_sign_in::AppSession>> {
        let mut tx = self.area.system().await?;
        let row = sqlx::query(crate::sql!(
            "select a.id, a.user_id, a.platform_session_id, a.app_node_id, \
             a.environment::text as env, a.deployment_id, a.created_at, a.expires_at \
             from app_sessions a join sessions s on s.id = a.platform_session_id \
             and s.user_id = a.user_id \
             where a.tenant_id = $1 and a.secret_hash = $2 and a.ended_at is null \
             and a.expires_at > now() and {SESSION_LIVES}"
        ))
        .bind(tenant)
        .bind(&secret::sha256(secret_value)[..])
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some(r) = row else {
            return Ok(None);
        };
        let env: String = r.try_get("env")?;
        let Some(environment) = app_sign_in::AppEnv::parse(&env) else {
            return Ok(None);
        };
        Ok(Some(app_sign_in::AppSession {
            id: r.try_get("id")?,
            binding: app_sign_in::AppBinding {
                tenant_id: tenant,
                app_id: r.try_get("app_node_id")?,
                environment,
                deployment_id: r.try_get("deployment_id")?,
            },
            user_id: r.try_get("user_id")?,
            platform_session_id: r.try_get("platform_session_id")?,
            created_at: r.try_get("created_at")?,
            expires_at: r.try_get("expires_at")?,
        }))
    }

    async fn end_app_session(&self, tenant: TenantId, secret_value: &str) -> Result<()> {
        let mut tx = self.area.system().await?;
        let ended: Option<(NodeId, Uuid)> = sqlx::query_as(
            "update app_sessions set ended_at = now() where tenant_id = $1 and secret_hash = $2 \
             and ended_at is null returning app_node_id, id",
        )
        .bind(tenant)
        .bind(&secret::sha256(secret_value)[..])
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((app, session)) = ended {
            crate::gateway_invalidations::postgres::record_in(
                &mut tx,
                &crate::gateway_invalidations::NewInvalidation::app_session_ended(
                    tenant, app, session,
                ),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn bind_email_grants(&self, user: UserId, session: Uuid, force: bool) -> Result<usize> {
        let mut tx = self.area.system().await?;
        // The throttle: one check per session per minute, unless forced. A session of another
        // user, or one that ended, binds nothing.
        let due: Option<Uuid> = sqlx::query_scalar(crate::sql!(
            "update sessions s set bind_checked_at = now() where s.id = $1 and s.user_id = $2 \
             and {SESSION_LIVES} \
             and ($3 or s.bind_checked_at is null \
                  or s.bind_checked_at < now() - make_interval(secs => $4)) returning s.id"
        ))
        .bind(session)
        .bind(user)
        .bind(force)
        .bind(BIND_CHECK_SECONDS as f64)
        .fetch_optional(&mut *tx)
        .await?;
        if due.is_none() {
            tx.commit().await?;
            return Ok(0);
        }
        let row: Option<(String, bool)> = sqlx::query_as(
            // Verified now: an identity of the user still has the address at its provider. After a
            // change there, the address can belong to another person (card PEOPLE).
            concat!(
                "select u.email, ",
                holds_address!("u"),
                " \
             from users u where u.id = $1 and u.deleted_at is null"
            ),
        )
        .bind(user)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((email, true)) = row else {
            tx.commit().await?;
            return Ok(0);
        };
        // The cheap check on the indexes of email grants and email app role grants first.
        let pending: bool = sqlx::query_scalar(concat!(
            "select exists (select 1 from grants where grantee_kind = 'email' and ",
            email_is!("grantee_email", "$1"),
            ") or exists (select 1 from app_role_grants where grantee_kind = 'email' and ",
            email_is!("grantee_email", "$1"),
            ")"
        ))
        .bind(&email)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        if !pending {
            return Ok(0);
        }
        crate::tenants::postgres::bind_email_grants_on_sign_in(&self.area, &email, user).await
    }

    async fn list_app_passwords(&self, ctx: &Context) -> Result<Vec<AppPassword>> {
        let user = require_user_actor(ctx)?;
        let mut tx = self.area.ctx(ctx).await?;
        let rows = sqlx::query(crate::sql!(
            "select {APP_PASSWORD_COLS} from app_passwords where tenant_id = $1 and user_id = $2 \
             order by created_at desc, id desc"
        ))
        .bind(ctx.tenant)
        .bind(user)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(app_password_from).collect()
    }

    async fn create_app_password(
        &self,
        ctx: &Context,
        name: String,
        expires_at: Option<OffsetDateTime>,
    ) -> Result<(AppPassword, String)> {
        let user = require_user_actor(ctx)?;
        let name = check_name("the name", &name, 100)?;
        let now = crate::now();
        if expires_at.is_some_and(|e| e <= now) {
            return Err(invalid("expires_at must be in the future"));
        }
        let mut tx = self.area.ctx(ctx).await?;
        // `for share`: a removal of the person waits and then ends this password too, or it came
        // first (card PEOPLE).
        let member: Option<i32> = sqlx::query_scalar(
            "select 1 from memberships where tenant_id = $1 and user_id = $2 for share",
        )
        .bind(ctx.tenant)
        .bind(user)
        .fetch_optional(&mut *tx)
        .await?;
        if member.is_none() {
            return Err(Error::not_found("tenant"));
        }
        let secret_value = secret::random_secret(APP_PASSWORD_PREFIX);
        let r = sqlx::query(crate::sql!(
            "insert into app_passwords (id, tenant_id, user_id, name, prefix, secret_hash, \
             created_at, created_kind, created_by, expires_at) \
             values ($1, $2, $3, $4, $5, $6, $7, 'user', $3, $8) returning {APP_PASSWORD_COLS}"
        ))
        .bind(AppPasswordId::new())
        .bind(ctx.tenant)
        .bind(user)
        .bind(&name)
        .bind(secret::display_prefix(&secret_value, APP_PASSWORD_PREFIX))
        .bind(&secret::sha256(&secret_value)[..])
        .bind(now)
        .bind(expires_at)
        .fetch_one(&mut *tx)
        .await?;
        let pw = app_password_from(&r)?;
        audit(
            &mut tx,
            ctx.tenant,
            &ctx.actor,
            "auth.app_password_created",
            "app_password",
            pw.id,
            serde_json::json!({ "name": pw.name }),
        )
        .await?;
        tx.commit().await?;
        Ok((pw, secret_value))
    }

    async fn revoke_app_password(&self, ctx: &Context, id: AppPasswordId) -> Result<()> {
        let user = require_user_actor(ctx)?;
        let mut tx = self.area.ctx(ctx).await?;
        let found: Option<Option<OffsetDateTime>> = sqlx::query_scalar(
            "select revoked_at from app_passwords where tenant_id = $1 and id = $2 and user_id = $3",
        )
        .bind(ctx.tenant)
        .bind(id)
        .bind(user)
        .fetch_optional(&mut *tx)
        .await?;
        match found {
            None => return Err(Error::not_found("app password")),
            Some(Some(_)) => {}
            Some(None) => {
                sqlx::query(
                    "update app_passwords set revoked_at = now(), revoked_kind = 'user', \
                     revoked_by = $3 where tenant_id = $1 and id = $2",
                )
                .bind(ctx.tenant)
                .bind(id)
                .bind(user)
                .execute(&mut *tx)
                .await?;
                audit(
                    &mut tx,
                    ctx.tenant,
                    &ctx.actor,
                    "auth.app_password_revoked",
                    "app_password",
                    id,
                    serde_json::json!({}),
                )
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    async fn authenticate_app_password_from(
        &self,
        email: &str,
        secret_value: &str,
        client: &crate::audit::events::ClientInfo,
    ) -> Result<Authenticated> {
        let refuse = || {
            unauthenticated(
                "the email or app password is wrong",
                "make a new app password in the web UI",
            )
        };
        if !secret_value.starts_with(APP_PASSWORD_PREFIX) {
            return Err(refuse());
        }
        let mut tx = self.area.system().await?;
        let r = sqlx::query(concat!(
            "select p.id, p.tenant_id, p.user_id from app_passwords p \
             join users u on u.id = p.user_id \
             join memberships m on m.tenant_id = p.tenant_id and m.user_id = p.user_id \
             where p.secret_hash = $1 and p.revoked_at is null \
             and (p.expires_at is null or p.expires_at > now()) \
             and ",
            email_is!("u.email", "$2"),
            " and u.deleted_at is null"
        ))
        .bind(&secret::sha256(secret_value)[..])
        .bind(email.trim())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(refuse)?;
        let id: AppPasswordId = r.try_get("id")?;
        let tenant: TenantId = r.try_get("tenant_id")?;
        let user: UserId = r.try_get("user_id")?;
        sqlx::query("update app_passwords set last_used_at = now() where id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        // At most one `auth.app_password_used` per password and hour: one statement reads the
        // audit table and writes, so all server processes share the check.
        let entry = crate::audit::events::app_password_used_entry(id, client).normalized()?;
        sqlx::query(
            "insert into audit (id, tenant_id, action, actor_kind, actor, target_type, \
             target_id, ip, user_agent, data) \
             select $1, $2, $3, 'user', $4, $5, $6, $7::inet, $8, $9 \
             where not exists (select 1 from audit where tenant_id = $2 and actor = $4 \
             and action = $3 and target_id = $6 and at > now() - make_interval(secs => $10))",
        )
        .bind(Uuid::now_v7())
        .bind(tenant)
        .bind(&entry.action)
        .bind(user)
        .bind(&entry.target_type)
        .bind(&entry.target_id)
        .bind(&entry.ip)
        .bind(&entry.user_agent)
        .bind(&entry.data)
        .bind(crate::audit::events::APP_PASSWORD_AUDIT_SECONDS as f64)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Authenticated {
            actor: Actor::user(user),
            bound_tenant: Some(tenant),
            scope: None,
            session_id: None,
        })
    }
}

/// The Postgres idempotency store (table `idempotency_keys`).
#[derive(Clone)]
pub struct PgIdempotencyStore {
    pool: PgPool,
}

impl PgIdempotencyStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn tx(&self, tenant: TenantId) -> Result<Transaction<'static, Postgres>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("select set_config('ruum.tenant_id', $1, true)")
            .bind(tenant.to_string())
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }
}

#[async_trait]
impl IdempotencyStore for PgIdempotencyStore {
    async fn begin_kept(
        &self,
        key: &KeyRef,
        method: &str,
        path: &str,
        request_hash: [u8; 32],
        keep: ::time::Duration,
    ) -> Result<Begin> {
        let mut tx = self.tx(key.tenant).await?;
        sqlx::query(
            "delete from idempotency_keys where tenant_id = $1 and actor = $2 and key = $3 \
             and expires_at <= now()",
        )
        .bind(key.tenant)
        .bind(key.actor)
        .bind(&key.key)
        .execute(&mut *tx)
        .await?;
        let inserted = sqlx::query(
            "insert into idempotency_keys (tenant_id, actor, key, method, path, request_hash, \
             expires_at) values ($1, $2, $3, $4, $5, $6, now() + make_interval(secs => $7)) \
             on conflict (tenant_id, actor, key) do nothing",
        )
        .bind(key.tenant)
        .bind(key.actor)
        .bind(&key.key)
        .bind(method)
        .bind(path)
        .bind(&request_hash[..])
        .bind(keep.as_seconds_f64())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if inserted == 1 {
            tx.commit().await?;
            return Ok(Begin::Fresh);
        }
        let r = sqlx::query(
            "select request_hash, status_code, response_body, response_headers \
             from idempotency_keys where tenant_id = $1 and actor = $2 and key = $3",
        )
        .bind(key.tenant)
        .bind(key.actor)
        .bind(&key.key)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        let hash: Vec<u8> = r.try_get("request_hash")?;
        if hash != request_hash {
            return Err(key_reused());
        }
        let status: Option<i16> = r.try_get("status_code")?;
        match status {
            None => Err(in_flight()),
            Some(code) => {
                let body: Option<Vec<u8>> = r.try_get("response_body")?;
                let headers: Option<serde_json::Value> = r.try_get("response_headers")?;
                Ok(Begin::Replay(StoredResponse {
                    status: code as u16,
                    headers: headers
                        .and_then(|h| serde_json::from_value(h).ok())
                        .unwrap_or_default(),
                    body: body.unwrap_or_default(),
                }))
            }
        }
    }

    async fn finish(&self, key: &KeyRef, response: &StoredResponse) -> Result<()> {
        // Never a secret in the table (decision 0001-7).
        let response = &crate::identity::idempotency::storable(response);
        let mut tx = self.tx(key.tenant).await?;
        sqlx::query(
            "update idempotency_keys set status_code = $4, response_body = $5, \
             response_headers = $6 where tenant_id = $1 and actor = $2 and key = $3",
        )
        .bind(key.tenant)
        .bind(key.actor)
        .bind(&key.key)
        .bind(response.status as i16)
        .bind(&response.body)
        .bind(serde_json::to_value(&response.headers).map_err(|e| Error::Internal(e.to_string()))?)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn abandon(&self, key: &KeyRef) -> Result<()> {
        let mut tx = self.tx(key.tenant).await?;
        sqlx::query(
            "delete from idempotency_keys where tenant_id = $1 and actor = $2 and key = $3",
        )
        .bind(key.tenant)
        .bind(key.actor)
        .bind(&key.key)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

/// Kimi re-check 2 of PUBQ-2: the session lookup of the optional sign-in on the public query
/// route runs in the public timeout scope, so a lookup blocked by a lock on `sessions` ends with
/// `504 statement_timeout` after the lock timeout instead of holding a core connection.
#[cfg(test)]
mod public_timeout_tests {
    use super::*;

    #[sqlx::test(migrations = "../../migrations")]
    async fn a_blocked_session_lookup_times_out_in_the_public_scope(
        _opts: sqlx::postgres::PgPoolOptions,
        connect: sqlx::postgres::PgConnectOptions,
    ) {
        use sqlx::Connection as _;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect_with(connect.clone())
            .await
            .expect("connect pool");
        let tokens: Arc<dyn TokenIssuer> = Arc::new(crate::identity::JwtTokenIssuer::generate(
            "https://ruum.localhost",
            "https://ruum.localhost",
        ));
        let store = PgIdentityStore::new(PgArea::new(pool.clone(), tokens));
        let mut holder = sqlx::PgConnection::connect_with(&connect)
            .await
            .expect("holder conn");
        sqlx::query("begin")
            .execute(&mut holder)
            .await
            .expect("begin holder");
        sqlx::query("lock table sessions in access exclusive mode")
            .execute(&mut holder)
            .await
            .expect("lock sessions");
        let started = std::time::Instant::now();
        let err = crate::db_pool::with_public_core_timeouts(store.session_by_secret("any-cookie"))
            .await
            .expect_err("a blocked lookup must time out");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(
            crate::db_pool::map_public_timeout(err).to_api().code,
            crate::error::ErrorCode::StatementTimeout
        );
        let _ = sqlx::query("rollback").execute(&mut holder).await;
        let _ = holder.close().await;
        pool.close().await;
    }
}

#[cfg(test)]
mod apply_tests {
    use super::*;
    use crate::authz::memory::MemoryAuthz;
    use crate::authz::{ConsistencyToken, ObjectRef, Relationship, SubjectRef};
    use tokio::sync::Notify;

    /// An engine whose writes wait until the test lets them go.
    #[derive(Default)]
    struct Gate {
        inner: MemoryAuthz,
        entered: Notify,
        release: Notify,
    }

    #[async_trait]
    impl Authz for Gate {
        async fn check(
            &self,
            subject: &SubjectRef,
            permission: &str,
            object: &ObjectRef,
            at_least: Option<&ConsistencyToken>,
        ) -> Result<bool> {
            self.inner
                .check(subject, permission, object, at_least)
                .await
        }
        async fn check_bulk(
            &self,
            subject: &SubjectRef,
            permission: &str,
            objects: &[ObjectRef],
        ) -> Result<Vec<bool>> {
            self.inner.check_bulk(subject, permission, objects).await
        }
        async fn write(&self, updates: Vec<RelationshipUpdate>) -> Result<ConsistencyToken> {
            self.entered.notify_one();
            self.release.notified().await;
            self.inner.write(updates).await
        }
        async fn read(&self, object: &ObjectRef) -> Result<Vec<Relationship>> {
            self.inner.read(object).await
        }
        async fn find(
            &self,
            object_type: &str,
            object_id: Option<&str>,
            relation: &str,
            subject: &SubjectRef,
            limit: u32,
        ) -> Result<Vec<Relationship>> {
            self.inner
                .find(object_type, object_id, relation, subject, limit)
                .await
        }
    }

    async fn tenant_tx(pool: &PgPool, t: TenantId) -> Transaction<'static, Postgres> {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("select set_config('ruum.tenant_id', $1, true)")
            .bind(t.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    }

    /// `PgArea::apply` keeps the outbox row locked until the engine has the change (the rule of
    /// `authz::outbox::apply`), so the outbox worker cannot send the same row again after a newer
    /// one; and it leaves no tenant setting on a pooled connection.
    #[sqlx::test(migrations = "../../migrations")]
    async fn apply_holds_the_outbox_row_until_the_engine_has_it(pool: PgPool) {
        let t = TenantId::new();
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "insert into tenants (id, name, kind, created_kind, created_by) \
             values ($1, 'test', 'personal', 'user', $2)",
        )
        .bind(t.0)
        .bind(Uuid::now_v7())
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut tx = tenant_tx(&pool, t).await;
        let update = RelationshipUpdate::Touch(Relationship {
            object: ObjectRef::new("node", "n1"),
            relation: "viewer".into(),
            subject: SubjectRef::object(ObjectRef::new("user", "u1")),
        });
        let id = crate::authz::outbox::enqueue(&mut tx, t, &[update])
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let gate = Arc::new(Gate::default());
        let mut area = PgArea::new(
            pool.clone(),
            Arc::new(super::super::memory::MemoryTokenIssuer::default()),
        );
        area.authz = Some(gate.clone());
        let task = tokio::spawn(async move { area.apply(Some((t, id))).await });
        gate.entered.notified().await;
        // While the engine write runs, the row is locked: the worker cannot take it.
        let mut tx = tenant_tx(&pool, t).await;
        let r = sqlx::query(
            "select id from authz_outbox where tenant_id = $1 and id = $2 for update nowait",
        )
        .bind(t.0)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await;
        assert!(
            matches!(&r, Err(sqlx::Error::Database(d)) if d.code().as_deref() == Some("55P03")),
            "the outbox row was not locked during the engine write: {r:?}"
        );
        drop(tx);
        gate.release.notify_one();
        task.await.unwrap().unwrap();
        assert_eq!(crate::authz::outbox::pending_count(&pool).await.unwrap(), 0);
        // No pooled connection keeps a tenant setting.
        let mut conn = pool.acquire().await.unwrap();
        let v: Option<String> =
            sqlx::query_scalar("select current_setting('ruum.tenant_id', true)")
                .fetch_one(&mut *conn)
                .await
                .unwrap();
        assert!(v.unwrap_or_default().is_empty());
    }
}
