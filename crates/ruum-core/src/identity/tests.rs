//! The conformance suite of the identity area: every test runs against the in-memory and the
//! Postgres implementation (`#[sqlx::test]`, one database per test).
//!
//! [`Area`] holds the four stores of the area. [`conformance!`] makes one test per
//! implementation from an `async fn(Area)`.

use super::*;
use crate::agents::AgentStore;
use crate::agents::oauth::OAuthServer;
use crate::error::ErrorCode;
use crate::nodes::NodeStore;
use crate::tenants::mail::MemoryMailer;
use crate::tenants::{RootCreated, Tenant, TenantStore};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The stores of the area under test.
pub(crate) struct Area {
    pub tenants: Arc<dyn TenantStore>,
    pub identity: Arc<dyn IdentityStore>,
    pub agents: Arc<dyn AgentStore>,
    pub oauth: Arc<dyn OAuthServer>,
    pub tokens: Arc<dyn TokenIssuer>,
    pub mailer: Arc<MemoryMailer>,
    /// The audit log the stores write to (decision 0003-4 checks read it).
    pub audit: Arc<dyn crate::audit::AuditLog>,
    pub pool: Option<sqlx::PgPool>,
    /// The in-memory engine that the in-memory stores write their tuples to (`None` for
    /// Postgres, whose tuples go to `authz_outbox`).
    pub authz: Option<Arc<crate::authz::memory::MemoryAuthz>>,
}

impl Area {
    /// The relationships of the tenant now, as `relation@type:id` strings of `tenant:<t>`. For
    /// the in-memory stores from the engine; for Postgres folded from the tenant's outbox (each
    /// batch in order: a touch adds, a delete removes), the state SpiceDB gets.
    pub async fn tenant_tuples(&self, tenant: TenantId) -> Vec<String> {
        use crate::authz::{Relationship, RelationshipUpdate};
        let object = format!("tenant:{tenant}");
        let fmt = |r: &Relationship| {
            format!(
                "{}@{}:{}",
                r.relation, r.subject.object.object_type, r.subject.object.object_id
            )
        };
        let mut out: Vec<String> = Vec::new();
        if let Some(authz) = &self.authz {
            for r in authz.all() {
                if r.object.to_string() == object {
                    out.push(fmt(&r));
                }
            }
        } else if let Some(pool) = &self.pool {
            let mut c = system(pool).await;
            let batches: Vec<serde_json::Value> = sqlx::query_scalar(
                "select updates from authz_outbox where tenant_id = $1 order by id",
            )
            .bind(tenant)
            .fetch_all(&mut *c)
            .await
            .unwrap();
            for b in batches {
                let ups: Vec<RelationshipUpdate> = serde_json::from_value(b).unwrap();
                for u in ups {
                    match u {
                        RelationshipUpdate::Touch(r) if r.object.to_string() == object => {
                            let k = fmt(&r);
                            if !out.contains(&k) {
                                out.push(k);
                            }
                        }
                        RelationshipUpdate::Delete(r) if r.object.to_string() == object => {
                            let k = fmt(&r);
                            out.retain(|x| *x != k);
                        }
                        _ => {}
                    }
                }
            }
        }
        out.sort();
        out
    }
}

impl Area {
    /// Sends the queued mails: the Postgres stores queue them in `mail_outbox` and the worker
    /// sends them (one round here); the in-memory stores sent them already.
    pub async fn deliver(&self) -> crate::mailing::outbox::Round {
        match &self.pool {
            Some(pool) => crate::mailing::outbox::run_once(
                pool,
                self.mailer.as_ref(),
                "https://ruum.localhost",
            )
            .await
            .unwrap(),
            None => crate::mailing::outbox::Round::default(),
        }
    }
}

/// A node store that knows only tenant roots, for the scope subtree checks of the in-memory
/// stores. Every other method is not used by the area.
#[derive(Default)]
pub(crate) struct Roots {
    roots: Mutex<HashMap<crate::ids::NodeId, TenantId>>,
}

impl RootCreated for Roots {
    fn root_created(&self, tenant: &Tenant, _owner: UserId) {
        self.roots
            .lock()
            .unwrap()
            .insert(tenant.root_node_id, tenant.id);
    }
}

#[async_trait]
impl NodeStore for Roots {
    async fn root(&self, _: &Context) -> Result<crate::nodes::Node> {
        unimplemented!()
    }
    async fn create(
        &self,
        _: &Context,
        _: crate::nodes::NewNode,
    ) -> Result<crate::journal::Written<crate::nodes::Node>> {
        unimplemented!()
    }
    async fn get(&self, _: &Context, _: crate::ids::NodeId) -> Result<crate::nodes::Node> {
        unimplemented!()
    }
    async fn get_by_path(&self, _: &Context, _: &str) -> Result<crate::nodes::Node> {
        unimplemented!()
    }
    async fn list_children(
        &self,
        _: &Context,
        _: crate::ids::NodeId,
        _: crate::nodes::ChildOrder,
        _: crate::paging::PageRequest,
    ) -> Result<crate::paging::Page<crate::nodes::Node>> {
        unimplemented!()
    }
    async fn rename(
        &self,
        _: &Context,
        _: crate::ids::NodeId,
        _: String,
        _: crate::nodes::OnConflict,
        _: Option<i64>,
    ) -> Result<crate::journal::Written<crate::nodes::Node>> {
        unimplemented!()
    }
    async fn move_node(
        &self,
        _: &Context,
        _: crate::ids::NodeId,
        _: crate::nodes::MoveRequest,
    ) -> Result<crate::journal::Written<crate::nodes::Node>> {
        unimplemented!()
    }
    async fn copy(
        &self,
        _: &Context,
        _: crate::ids::NodeId,
        _: crate::nodes::CopyRequest,
    ) -> Result<crate::journal::Written<crate::nodes::Node>> {
        unimplemented!()
    }
    async fn trash(
        &self,
        _: &Context,
        _: crate::ids::NodeId,
        _: Option<i64>,
    ) -> Result<crate::journal::Written<crate::nodes::Node>> {
        unimplemented!()
    }
    async fn restore(
        &self,
        _: &Context,
        _: crate::ids::NodeId,
        _: crate::nodes::RestoreRequest,
    ) -> Result<crate::journal::Written<crate::nodes::Node>> {
        unimplemented!()
    }
    async fn list_trash(
        &self,
        _: &Context,
        _: bool,
        _: crate::paging::PageRequest,
    ) -> Result<crate::paging::Page<crate::nodes::Node>> {
        unimplemented!()
    }
    async fn purge(
        &self,
        _: &Context,
        _: crate::ids::NodeId,
    ) -> Result<crate::journal::Written<()>> {
        unimplemented!()
    }
    async fn empty_trash(&self, _: &Context) -> Result<(u32, Option<crate::journal::ChangeInfo>)> {
        unimplemented!()
    }
    async fn path_of(&self, _: &Context, _: crate::ids::NodeId) -> Result<String> {
        unimplemented!()
    }
    async fn ancestors(
        &self,
        ctx: &Context,
        id: crate::ids::NodeId,
    ) -> Result<Vec<crate::ids::NodeId>> {
        match self.roots.lock().unwrap().get(&id) {
            Some(t) if *t == ctx.tenant => Ok(vec![]),
            _ => Err(Error::not_found("node")),
        }
    }
}

/// The in-memory area, with a node store that knows the tenant roots.
pub(crate) fn memory() -> Area {
    memory_with_area().0
}

/// [`memory`] and the state behind it.
pub(crate) fn memory_with_area() -> (Area, Arc<memory::MemoryArea>) {
    let roots = Arc::new(Roots::default());
    let mailer = Arc::new(MemoryMailer::default());
    let tokens: Arc<dyn TokenIssuer> = Arc::new(memory::MemoryTokenIssuer::default());
    let authz = Arc::new(crate::authz::memory::MemoryAuthz::new(
        crate::authz::schema::Schema::contract(),
    ));
    let audit: Arc<dyn crate::audit::AuditLog> =
        Arc::new(crate::audit::memory::MemoryAuditLog::default());
    let area = Arc::new(memory::MemoryArea::new(memory::MemoryDeps {
        tokens: tokens.clone(),
        authz: Some(authz.clone()),
        nodes: Some(roots.clone()),
        root_created: Some(roots),
        mailer: mailer.clone(),
        audit: Some(audit.clone()),
        ..memory::MemoryDeps::default()
    }));
    let stores = Area {
        tenants: Arc::new(crate::tenants::memory::MemoryTenantStore::new(area.clone())),
        identity: Arc::new(memory::MemoryIdentityStore::new(area.clone())),
        agents: Arc::new(crate::agents::memory::MemoryAgentStore::new(area.clone())),
        oauth: Arc::new(crate::agents::oauth::MemoryOAuthServer::new(area.clone())),
        tokens,
        mailer,
        audit,
        pool: None,
        authz: Some(authz),
    };
    (stores, area)
}

/// The Postgres area on a test database.
pub(crate) fn postgres(pool: sqlx::PgPool) -> Area {
    let mailer = Arc::new(MemoryMailer::default());
    let tokens: Arc<dyn TokenIssuer> = Arc::new(memory::MemoryTokenIssuer::default());
    let mut area = postgres::PgArea::new(pool.clone(), tokens.clone());
    area.mailer = mailer.clone();
    Area {
        tenants: Arc::new(crate::tenants::postgres::PgTenantStore::new(area.clone())),
        identity: Arc::new(postgres::PgIdentityStore::new(area.clone())),
        agents: Arc::new(crate::agents::postgres::PgAgentStore::new(area.clone())),
        oauth: Arc::new(crate::agents::postgres::PgOAuthServer::new(area)),
        tokens,
        mailer,
        audit: Arc::new(crate::audit::postgres::PgAuditLog::new(pool.clone())),
        pool: Some(pool),
        authz: None,
    }
}

/// How long a conformance test waits for a connection of its test pool (backlog T-220, card
/// OPS-6). sqlx's own default is 30 seconds; the CI unit job saw the Postgres service stall
/// for about that long under load (`PoolTimedOut` at the test pool setup). A test that holds its
/// connections still fails, after this time.
pub(crate) const TEST_POOL_ACQUIRE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(120);

/// The pool of one `#[sqlx::test]` conformance test: sqlx's options for the test database (at
/// most 5 connections, borrowed from sqlx's shared pool) with [`TEST_POOL_ACQUIRE_TIMEOUT`].
pub(crate) async fn test_pool(
    opts: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) -> sqlx::PgPool {
    opts.acquire_timeout(TEST_POOL_ACQUIRE_TIMEOUT)
        .connect_with(connect)
        .await
        .expect("failed to connect test pool")
}

/// Closes the pool of a test as `#[sqlx::test]` does with the pools it makes: so that sqlx can
/// drop the test database afterwards, and the borrowed connections go back to sqlx's pool.
pub(crate) async fn close_test_pool(pool: sqlx::PgPool) {
    if tokio::time::timeout(std::time::Duration::from_secs(10), pool.close())
        .await
        .is_err()
    {
        eprintln!("a conformance test held onto its pool after it ended");
    }
}

/// The pool of one `#[sqlx::test]` whose services may keep the pool after the test (backlog
/// T-222, card OPS-7): the test's own pool on sqlx's test database, at most 5 connections, with
/// [`TEST_POOL_ACQUIRE_TIMEOUT`], NOT borrowed from sqlx's shared pool. sqlx's test pools take
/// their connection slots from one shared pool of 20 and give them back only when the test pool
/// itself is dropped; services that hold one another (an `Arc` cycle) never drop it, so each
/// such test took up to 5 slots for good, and the later tests of the binary failed with
/// `failed to connect to setup test database: PoolTimedOut`. A leaked pool of its own costs
/// nothing once it is closed ([`close_test_pool`]: no open connection, so sqlx can still drop
/// the test database).
pub(crate) async fn detached_test_pool(connect: sqlx::postgres::PgConnectOptions) -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .idle_timeout(Some(std::time::Duration::from_secs(1)))
        .acquire_timeout(TEST_POOL_ACQUIRE_TIMEOUT)
        .connect_with(connect)
        .await
        .expect("failed to connect test pool")
}

/// Runs `test` on a [`detached_test_pool`] and closes the pool after it ([`close_test_pool`]).
/// The test takes `(opts, connect)` from `#[sqlx::test]` and passes `connect` here.
pub(crate) async fn with_detached_test_pool<F, Fut>(
    connect: sqlx::postgres::PgConnectOptions,
    test: F,
) where
    F: FnOnce(sqlx::PgPool) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let pool = detached_test_pool(connect).await;
    test(pool.clone()).await;
    close_test_pool(pool).await;
}

/// One test per implementation for each `async fn(Area)` named.
#[macro_export]
#[doc(hidden)]
macro_rules! conformance {
    ($($name:ident),* $(,)?) => {
        mod memory_impl {
            $(
                #[tokio::test]
                async fn $name() {
                    super::$name($crate::identity::tests::memory()).await
                }
            )*
        }
        mod postgres_impl {
            $(
                #[sqlx::test(migrations = "../../migrations")]
                async fn $name(
                    opts: sqlx::postgres::PgPoolOptions,
                    connect: sqlx::postgres::PgConnectOptions,
                ) {
                    let pool = $crate::identity::tests::test_pool(opts, connect).await;
                    super::$name($crate::identity::tests::postgres(pool.clone())).await;
                    $crate::identity::tests::close_test_pool(pool).await;
                }
            )*
        }
    };
}

/// The error code of a result.
pub(crate) fn code<T: std::fmt::Debug>(r: Result<T>) -> ErrorCode {
    match r {
        Err(e) => e.to_api().code,
        Ok(v) => panic!("expected an error, got {v:?}"),
    }
}

/// A verified login for `email`.
pub(crate) fn login(email: &str) -> VerifiedLogin {
    VerifiedLogin {
        issuer: "https://idp.ruum.test".into(),
        subject: Uuid::now_v7().to_string(),
        email: Some(email.into()),
        email_verified: true,
        name: Some(format!("User {email}")),
        id_token: None,
    }
}

/// A new user with a unique email.
pub(crate) async fn user(a: &Area, name: &str) -> User {
    let email = format!("{name}-{}@example.test", Uuid::now_v7().simple());
    a.identity
        .upsert_from_login(&login(&email))
        .await
        .expect(FIXTURE_FIRST_QUERY)
}

/// The panic message of the fixtures' first query ([`user`]). deploy/staging/release.sh
/// counts a test as the CI flake T-220 (card OPS-6) only when it failed with this message and
/// `PoolTimedOut`, or at the test pool setup: so a `PoolTimedOut` in a test body or in the code
/// under test (a leaked connection) is never rerun. Keep the two in step.
pub(crate) const FIXTURE_FIRST_QUERY: &str = "conformance fixture user: first query";

/// The context of `user` in `tenant`.
pub(crate) fn ctx(tenant: TenantId, user: UserId) -> Context {
    Context {
        tenant,
        actor: Actor::user(user),
        scope: None,
        idempotency_key: None,
    }
}

async fn login_makes_a_user_with_a_personal_tenant(a: Area) {
    let l = login("mari@example.test");
    let u = a.identity.upsert_from_login(&l).await.unwrap();
    assert!(u.email_verified);
    assert_eq!(u.email, "mari@example.test");
    let again = a.identity.upsert_from_login(&l).await.unwrap();
    assert_eq!(again.id, u.id);
    let tenants = a.tenants.list_for_user(u.id).await.unwrap();
    assert_eq!(tenants.len(), 1);
    assert_eq!(tenants[0].0.id, u.home_tenant_id);
    assert_eq!(tenants[0].0.kind, crate::tenants::TenantKind::Personal);
    assert_eq!(tenants[0].1, crate::tenants::MemberRole::Owner);
    assert_eq!(a.identity.identities_of(u.id).await.unwrap().len(), 1);
    assert_eq!(a.identity.get_user(u.id).await.unwrap().id, u.id);
    assert_eq!(
        code(a.identity.get_user(UserId::new()).await),
        ErrorCode::NotFound
    );
    if let Some(pool) = &a.pool {
        // The personal root and its tuples are in the database and in the outbox.
        let n: i64 = sqlx::query_scalar("select count(*) from authz_outbox where tenant_id = $1")
            .bind(u.home_tenant_id)
            .fetch_one(&mut *system(pool).await)
            .await
            .unwrap();
        assert_eq!(n, 1);
    }
}

/// A connection with `ruum.system = on`, for checks of the tests.
pub(crate) async fn system(pool: &sqlx::PgPool) -> sqlx::pool::PoolConnection<sqlx::Postgres> {
    let mut c = pool.acquire().await.unwrap();
    sqlx::query("select set_config('ruum.system', 'on', false)")
        .execute(&mut *c)
        .await
        .unwrap();
    c
}

async fn only_a_verified_email_links_identities(a: Area) {
    let first = a
        .identity
        .upsert_from_login(&login("kati@example.test"))
        .await
        .unwrap();
    // Another provider with the same verified email: the same user.
    let linked = a
        .identity
        .upsert_from_login(&login("KATI@example.test"))
        .await
        .unwrap();
    assert_eq!(linked.id, first.id);
    assert_eq!(a.identity.identities_of(first.id).await.unwrap().len(), 2);
    // An unverified email never takes the address.
    let mut l = login("kati@example.test");
    l.email_verified = false;
    let other = a.identity.upsert_from_login(&l).await.unwrap();
    assert_ne!(other.id, first.id);
    assert!(!other.email_verified);
    assert_eq!(
        a.identity
            .find_verified_email("kati@example.test")
            .await
            .unwrap()
            .map(|u| u.id),
        Some(first.id)
    );
}

async fn sessions_start_find_and_end(a: Area) {
    let u = user(&a, "s").await;
    let other = user(&a, "o").await;
    let (s, secret) = a
        .identity
        .create_session(u.id, Some("test".into()))
        .await
        .unwrap();
    assert_eq!(
        a.identity.session_by_secret(&secret).await.unwrap().id,
        s.id
    );
    assert_eq!(
        code(a.identity.session_by_secret("nope").await),
        ErrorCode::NotFound
    );
    let list = a.identity.sessions_of(u.id).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(
        code(a.identity.end_session(other.id, s.id).await),
        ErrorCode::NotFound
    );
    a.identity.end_session(u.id, s.id).await.unwrap();
    assert_eq!(
        code(a.identity.session_by_secret(&secret).await),
        ErrorCode::NotFound
    );
    assert!(a.identity.sessions_of(u.id).await.unwrap().is_empty());
    assert_eq!(
        code(a.identity.end_session(u.id, s.id).await),
        ErrorCode::NotFound
    );
}

async fn app_passwords_are_the_user_in_one_tenant(a: Area) {
    let u = user(&a, "webdav").await;
    let other = user(&a, "other").await;
    let c = ctx(u.home_tenant_id, u.id);
    let (pw, secret) = a
        .identity
        .create_app_password(&c, "Finder".into(), None)
        .await
        .unwrap();
    assert!(secret.starts_with(APP_PASSWORD_PREFIX));
    assert_eq!(secret.len(), APP_PASSWORD_PREFIX.len() + 43);
    assert!(secret.starts_with(&pw.prefix));
    assert_eq!(a.identity.list_app_passwords(&c).await.unwrap().len(), 1);
    let who = a
        .identity
        .authenticate_app_password(&u.email, &secret)
        .await
        .unwrap();
    assert_eq!(who.actor, Actor::user(u.id));
    assert_eq!(who.bound_tenant, Some(u.home_tenant_id));
    // Decision 0003-4: a second sign-in within the hour writes no second audit row.
    let client = crate::audit::events::ClientInfo {
        ip: Some("198.51.100.4".into()),
        user_agent: Some("WebDAVFS/3.0".into()),
    };
    a.identity
        .authenticate_app_password_from(&u.email, &secret, &client)
        .await
        .unwrap();
    let used: Vec<_> = audit_actions(&a, u.home_tenant_id)
        .await
        .into_iter()
        .filter(|e| e.action == "auth.app_password_used")
        .collect();
    assert_eq!(used.len(), 1);
    assert_eq!(used[0].actor, Actor::user(u.id));
    assert_eq!(
        used[0].target_id.as_deref(),
        Some(pw.id.to_string().as_str())
    );
    assert_eq!(
        code(
            a.identity
                .authenticate_app_password(&other.email, &secret)
                .await
        ),
        ErrorCode::Unauthenticated
    );
    // Not a member of the other user's tenant.
    assert_eq!(
        code(
            a.identity
                .create_app_password(&ctx(other.home_tenant_id, u.id), "x".into(), None)
                .await
        ),
        ErrorCode::NotFound
    );
    // Another user's password is not found.
    assert_eq!(
        code(
            a.identity
                .revoke_app_password(&ctx(u.home_tenant_id, other.id), pw.id)
                .await
        ),
        ErrorCode::NotFound
    );
    // Agents cannot make app passwords.
    let mut agent_ctx = c.clone();
    agent_ctx.actor = Actor {
        actor: crate::actor::PrincipalRef {
            kind: crate::actor::PrincipalKind::Agent,
            id: crate::ids::PrincipalId(Uuid::now_v7()),
        },
        on_behalf_of: Some(u.id),
    };
    assert_eq!(
        code(
            a.identity
                .create_app_password(&agent_ctx, "x".into(), None)
                .await
        ),
        ErrorCode::UserRequired
    );
    a.identity.revoke_app_password(&c, pw.id).await.unwrap();
    assert_eq!(
        code(
            a.identity
                .authenticate_app_password(&u.email, &secret)
                .await
        ),
        ErrorCode::Unauthenticated
    );
    let listed = a.identity.list_app_passwords(&c).await.unwrap();
    assert!(listed[0].revoked_at.is_some());
    assert_eq!(
        code(
            a.identity
                .create_app_password(
                    &c,
                    "past".into(),
                    Some(crate::now() - time::Duration::hours(1))
                )
                .await
        ),
        ErrorCode::ValidationFailed
    );
}

async fn the_token_issuer_signs_what_it_verifies(a: Area) {
    let u = user(&a, "t").await;
    let t = issue_user_token(a.tokens.as_ref(), u.id, 60).unwrap();
    let c = a.tokens.verify(&t).unwrap();
    assert_eq!(c.sub, u.id.0);
    assert_eq!(c.typ, TokenType::User);
}

async fn preferences_belong_to_one_user(a: Area) {
    let mari = user(&a, "mari").await;
    let jaan = user(&a, "jaan").await;
    assert_eq!(
        a.identity.preferences_of(mari.id).await.unwrap(),
        UserPreferences::default()
    );
    let p = a
        .identity
        .set_locale(mari.id, Some("et".into()))
        .await
        .unwrap();
    assert_eq!(p.locale.as_deref(), Some("et"));
    assert_eq!(
        a.identity
            .preferences_of(mari.id)
            .await
            .unwrap()
            .locale
            .as_deref(),
        Some("et")
    );
    // Another user keeps their own preferences.
    assert_eq!(
        a.identity.preferences_of(jaan.id).await.unwrap().locale,
        None
    );
    // A new sign-in keeps the preference.
    let again = a
        .identity
        .upsert_from_login(&login(&mari.email))
        .await
        .unwrap();
    assert_eq!(again.id, mari.id);
    assert_eq!(
        a.identity
            .preferences_of(mari.id)
            .await
            .unwrap()
            .locale
            .as_deref(),
        Some("et")
    );
    // `None` clears it.
    let cleared = a.identity.set_locale(mari.id, None).await.unwrap();
    assert_eq!(cleared.locale, None);
    // An unknown user is not found.
    assert_eq!(
        code(a.identity.preferences_of(UserId::new()).await),
        ErrorCode::NotFound
    );
    assert_eq!(
        code(
            a.identity
                .set_locale(UserId::new(), Some("et".into()))
                .await
        ),
        ErrorCode::NotFound
    );
}

#[test]
fn locale_tags() {
    for ok in [
        "en",
        "et",
        "fil",
        "en-GB",
        "es-419",
        "sr-Latn",
        "sr-Latn-RS",
        "en-XA",
    ] {
        assert!(valid_locale(ok), "{ok}");
        assert!(check_locale(Some(ok)).is_ok());
    }
    for bad in [
        "",
        "e",
        "EN",
        "en_GB",
        "en-gb",
        "english",
        "en-GB-x",
        "et-",
        "-et",
        "en-Latn-gb",
    ] {
        assert!(!valid_locale(bad), "{bad}");
        assert_eq!(code(check_locale(Some(bad))), ErrorCode::ValidationFailed);
    }
    assert!(check_locale(None).is_ok());
}

/// Card ADMIN-2, backlog P-152: sign-up names a personal space with the person's plain name, no
/// suffix in any language; a name the person changes later stays.
async fn a_personal_space_is_named_with_the_plain_name(a: Area) {
    let mut l = login("neeme@example.test");
    l.name = Some("  Neeme Praks ".into());
    let u = a.identity.upsert_from_login(&l).await.unwrap();
    let t = a.tenants.find(u.home_tenant_id).await.unwrap();
    assert_eq!(t.kind, crate::tenants::TenantKind::Personal);
    assert_eq!(t.name, "Neeme Praks");
    // No name from the provider: the part of the email before `@`, as the display name.
    let mut l = login("tiina.tamm@example.test");
    l.name = None;
    let u2 = a.identity.upsert_from_login(&l).await.unwrap();
    assert_eq!(
        a.tenants.find(u2.home_tenant_id).await.unwrap().name,
        "tiina.tamm"
    );
    // A long name is cut at 100 characters, the limit of tenant names.
    let mut l = login("long@example.test");
    l.name = Some("Ä".repeat(140));
    let u3 = a.identity.upsert_from_login(&l).await.unwrap();
    assert_eq!(
        a.tenants.find(u3.home_tenant_id).await.unwrap().name,
        "Ä".repeat(100)
    );
    // Control characters from the provider do not reach the name.
    let mut l = login("ctl@example.test");
    l.name = Some("Mari\u{7}\nTamm".into());
    let u4 = a.identity.upsert_from_login(&l).await.unwrap();
    assert_eq!(
        a.tenants.find(u4.home_tenant_id).await.unwrap().name,
        "MariTamm"
    );
    // A name the person chose stays, also on the next sign-in.
    a.tenants
        .update(
            &ctx(u.home_tenant_id, u.id),
            Some("Garden notes".into()),
            None,
        )
        .await
        .unwrap();
    a.identity
        .upsert_from_login(&login_again(&u, &a).await)
        .await
        .unwrap();
    assert_eq!(
        a.tenants.find(u.home_tenant_id).await.unwrap().name,
        "Garden notes"
    );
}

/// The login of an identity that `u` already has.
async fn login_again(u: &User, a: &Area) -> VerifiedLogin {
    let id = a.identity.identities_of(u.id).await.unwrap().remove(0);
    VerifiedLogin {
        issuer: id.issuer,
        subject: id.subject,
        email: Some(u.email.clone()),
        email_verified: true,
        name: Some(u.display_name.clone()),
        id_token: None,
    }
}

/// Card ADMIN-1: a session keeps the identity of the sign-in that made it, and only while that
/// identity belongs to the session's user and the session lives.
async fn sessions_keep_their_sign_in_identity(a: Area) {
    let first = login("tiina@example.test");
    let u = a.identity.upsert_from_login(&first).await.unwrap();
    let second = login("TIINA@example.test");
    assert_eq!(
        a.identity.upsert_from_login(&second).await.unwrap().id,
        u.id
    );
    let (s1, _) = a
        .identity
        .create_session_signed_in(u.id, None, &first.issuer, &first.subject)
        .await
        .unwrap();
    let (s2, _) = a
        .identity
        .create_session_signed_in(u.id, None, &second.issuer, &second.subject)
        .await
        .unwrap();
    let (i1, at1) = a.identity.session_identity(s1.id).await.unwrap().unwrap();
    assert_eq!(at1, s1.created_at);
    assert_eq!(
        (i1.issuer.as_str(), i1.subject.as_str()),
        (first.issuer.as_str(), first.subject.as_str())
    );
    assert_eq!(i1.user_id, u.id);
    let (i2, _) = a.identity.session_identity(s2.id).await.unwrap().unwrap();
    assert_eq!(i2.subject, second.subject);
    // An identity of another user is kept as none.
    let other = login("other@example.test");
    a.identity.upsert_from_login(&other).await.unwrap();
    let (s3, _) = a
        .identity
        .create_session_signed_in(u.id, None, &other.issuer, &other.subject)
        .await
        .unwrap();
    assert!(a.identity.session_identity(s3.id).await.unwrap().is_none());
    // A plain session has none; an ended or unknown session has none.
    let (s4, _) = a.identity.create_session(u.id, None).await.unwrap();
    assert!(a.identity.session_identity(s4.id).await.unwrap().is_none());
    a.identity.end_session(u.id, s1.id).await.unwrap();
    assert!(a.identity.session_identity(s1.id).await.unwrap().is_none());
    assert!(
        a.identity
            .session_identity(Uuid::now_v7())
            .await
            .unwrap()
            .is_none()
    );
}

/// The audit entries of `action` in the user's home tenant.
async fn home_audit(a: &Area, u: &User, action: &str) -> Vec<crate::audit::AuditEntry> {
    audit_actions(a, u.home_tenant_id)
        .await
        .into_iter()
        .filter(|e| e.action == action)
        .collect()
}

/// Card MAIL-1, AUTH-1: an identity linked by its verified address is never silent. The account
/// gets an audit entry and a notice at every address that it is known by, also the one that an
/// identity of the account moved to while another identity still holds the account's address; a
/// first sign-in and a repeated one tell nobody.
async fn a_linked_identity_is_audited_and_noticed(a: Area) {
    let old = format!("info-{}@firm.test", Uuid::now_v7().simple());
    let new = format!("alice-{}@firm.test", Uuid::now_v7().simple());
    let first = login(&old);
    let alice = a.identity.upsert_from_login(&first).await.unwrap();
    a.identity.upsert_from_login(&first).await.unwrap();
    a.deliver().await;
    assert!(a.mailer.sent().is_empty());
    assert!(home_audit(&a, &alice, IDENTITY_LINKED).await.is_empty());

    // A second identity links while Alice holds `old`.
    let second = login(&old);
    let linked = a.identity.upsert_from_login(&second).await.unwrap();
    assert_eq!(linked.id, alice.id);
    assert_eq!(home_audit(&a, &alice, IDENTITY_LINKED).await.len(), 1);
    a.deliver().await;
    let first_link = a.mailer.sent();
    assert_eq!(first_link.len(), 1);
    assert_eq!(first_link[0].to, old);

    // Her first identity's address changes at the provider: that identity follows, her account
    // keeps `old` (and `second` still holds `old`).
    let mut moved = first.clone();
    moved.email = Some(new.clone());
    let same = a.identity.upsert_from_login(&moved).await.unwrap();
    assert_eq!((same.id, same.email.as_str()), (alice.id, old.as_str()));
    let ids = a.identity.identities_of(alice.id).await.unwrap();
    let moved_id = ids.iter().find(|i| i.subject == first.subject).unwrap();
    assert_eq!(moved_id.email.as_deref(), Some(new.as_str()));
    assert!(moved_id.email_verified);
    a.identity.upsert_from_login(&moved).await.unwrap();
    assert_eq!(
        home_audit(&a, &alice, IDENTITY_EMAIL_CHANGED).await.len(),
        1,
        "one entry for one change"
    );
    // One notice to the address of until now: it does not name the new one.
    a.deliver().await;
    let told: Vec<_> = a.mailer.sent().into_iter().skip(1).collect();
    assert_eq!(told.len(), 1, "one notice for one change");
    assert_eq!(told[0].to, old);
    assert!(told[0].subject.contains("changed"), "{}", told[0].subject);
    assert!(!told[0].body.contains(&new) && !told[0].html.as_ref().unwrap().contains(&new));
    assert!(
        a.identity
            .find_verified_email(&new)
            .await
            .unwrap()
            .is_none()
    );

    // A third identity with `old` links while `second` still holds `old`, and both addresses hear.
    let third = login(&old);
    let linked = a.identity.upsert_from_login(&third).await.unwrap();
    assert_eq!(linked.id, alice.id);
    let entries = home_audit(&a, &alice, IDENTITY_LINKED).await;
    assert_eq!(entries.len(), 2);
    let ids = a.identity.identities_of(alice.id).await.unwrap();
    assert_eq!(ids.len(), 3);
    assert!(
        ids.iter()
            .any(|i| entries[1].target_id == Some(i.id.to_string())
                && i.subject == third.subject
                && i.email == third.email)
    );
    a.deliver().await;
    let sent = a.mailer.sent().into_iter().skip(2);
    let mut to: Vec<String> = sent.map(|m| m.to).collect();
    to.sort();
    assert_eq!(to, vec![new, old], "both addresses hear of it");
}

/// A sign-in with a new identity links to an existing account only while that account holds the
/// address now (`holds_address!` / `address_of`), matching ASCII case only.
async fn a_new_identity_links_only_while_the_account_holds_the_address(a: Area) {
    // 1. Normal link across providers, ignoring ASCII case.
    let base = format!("alice-{}@corp.test", Uuid::now_v7().simple());
    let alice = a.identity.upsert_from_login(&login(&base)).await.unwrap();
    let mut other_idp = login(&base.to_ascii_uppercase());
    other_idp.issuer = "https://other-idp.ruum.test".into();
    let linked = a.identity.upsert_from_login(&other_idp).await.unwrap();
    assert_eq!(linked.id, alice.id);
    assert_eq!(a.identity.identities_of(alice.id).await.unwrap().len(), 2);

    // 2. Non-ASCII case folding (Kelvin sign U+212A vs ASCII `k`) does not link (`email_is!`).
    let suffix = format!("{}@corp.test", Uuid::now_v7().simple());
    let k_user = a
        .identity
        .upsert_from_login(&login(&format!("k-{suffix}")))
        .await
        .unwrap();
    let kelvin_user = a
        .identity
        .upsert_from_login(&login(&format!("\u{212a}-{suffix}")))
        .await
        .unwrap();
    assert_ne!(kelvin_user.id, k_user.id);
    assert_eq!(a.identity.identities_of(k_user.id).await.unwrap().len(), 1);

    // 3. Address moved at the provider: the account no longer holds it, so a new identity makes
    //    its own account (with `email_verified = false` while the old row keeps `users_email_key`).
    let carol_old = format!("carol-{}@corp.test", Uuid::now_v7().simple());
    let carol_new = format!("carol-moved-{}@other.test", Uuid::now_v7().simple());
    let carol_first = login(&carol_old);
    let carol = a.identity.upsert_from_login(&carol_first).await.unwrap();
    let mut carol_moved = carol_first.clone();
    carol_moved.email = Some(carol_new);
    assert_eq!(
        a.identity.upsert_from_login(&carol_moved).await.unwrap().id,
        carol.id
    );
    assert!(
        a.identity
            .find_verified_email(&carol_old)
            .await
            .unwrap()
            .is_none()
    );
    a.deliver().await;
    let told = a.mailer.sent().len();
    let newcomer = a
        .identity
        .upsert_from_login(&login(&carol_old.to_ascii_uppercase()))
        .await
        .unwrap();
    assert_ne!(newcomer.id, carol.id);
    assert!(!newcomer.email_verified);
    assert_eq!(a.identity.identities_of(carol.id).await.unwrap().len(), 1);
    let newcomer_ids = a.identity.identities_of(newcomer.id).await.unwrap();
    assert_eq!(newcomer_ids.len(), 1);
    assert!(newcomer_ids[0].email_verified);
    assert!(home_audit(&a, &carol, IDENTITY_LINKED).await.is_empty());
    a.deliver().await;
    assert_eq!(a.mailer.sent().len(), told, "no link, so no notice");

    // 4. Address no longer verified at the provider: a new identity makes its own account.
    let dan_email = format!("dan-{}@corp.test", Uuid::now_v7().simple());
    let dan_first = login(&dan_email);
    let dan = a.identity.upsert_from_login(&dan_first).await.unwrap();
    let mut dan_unverified = dan_first.clone();
    dan_unverified.email_verified = false;
    assert_eq!(
        a.identity
            .upsert_from_login(&dan_unverified)
            .await
            .unwrap()
            .id,
        dan.id
    );
    assert!(
        a.identity
            .find_verified_email(&dan_email)
            .await
            .unwrap()
            .is_none()
    );
    a.deliver().await;
    let told = a.mailer.sent().len();
    let separate = a
        .identity
        .upsert_from_login(&login(&dan_email))
        .await
        .unwrap();
    assert_ne!(separate.id, dan.id);
    assert!(!separate.email_verified);
    assert_eq!(a.identity.identities_of(dan.id).await.unwrap().len(), 1);
    assert!(home_audit(&a, &dan, IDENTITY_LINKED).await.is_empty());
    a.deliver().await;
    assert_eq!(a.mailer.sent().len(), told, "no link, so no notice");

    // Once Dan's identity is verified again, Dan holds the address and a second provider links.
    assert_eq!(
        a.identity.upsert_from_login(&dan_first).await.unwrap().id,
        dan.id
    );
    assert_eq!(
        a.identity
            .find_verified_email(&dan_email)
            .await
            .unwrap()
            .map(|u| u.id),
        Some(dan.id)
    );
    let dan_second = a
        .identity
        .upsert_from_login(&login(&dan_email))
        .await
        .unwrap();
    assert_eq!(dan_second.id, dan.id);
    assert_eq!(a.identity.identities_of(dan.id).await.unwrap().len(), 2);

    // 5. Whitespace in the address clears `email_verified` (`checked_login`) and never links.
    let eve_email = format!("eve-{}@corp.test", Uuid::now_v7().simple());
    let eve = a
        .identity
        .upsert_from_login(&login(&eve_email))
        .await
        .unwrap();
    let spaced = a
        .identity
        .upsert_from_login(&login(&format!(" {eve_email} ")))
        .await
        .unwrap();
    assert_ne!(spaced.id, eve.id);
    assert!(!spaced.email_verified);
}

/// Concurrent sign-ins stay consistent: two new identities with the same verified email link to
/// one account, the same new identity resolves to one account with one identity, and a concurrent
/// address move and new sign-in resolve cleanly in one order or the other.
async fn concurrent_sign_ins_stay_consistent(a: Area) {
    // Two distinct new identities with the same verified email. The pairs repeat, because their
    // statements meet in a different order each time.
    for _ in 0..10 {
        let shared = format!("both-{}@corp.test", Uuid::now_v7().simple());
        let mut l1 = login(&shared);
        l1.issuer = "https://idp-a.ruum.test".into();
        let mut l2 = login(&shared);
        l2.issuer = "https://idp-b.ruum.test".into();
        let (r1, r2) = tokio::join!(
            a.identity.upsert_from_login(&l1),
            a.identity.upsert_from_login(&l2),
        );
        let (u1, u2) = (r1.unwrap(), r2.unwrap());
        assert_eq!(u1.id, u2.id);
        assert_eq!(a.identity.identities_of(u1.id).await.unwrap().len(), 2);
    }

    // The same new `(issuer, subject)` signing in twice at the same time.
    let dup = login(&format!("dup-{}@corp.test", Uuid::now_v7().simple()));
    let (r1, r2) = tokio::join!(
        a.identity.upsert_from_login(&dup),
        a.identity.upsert_from_login(&dup),
    );
    let (u1, u2) = (r1.unwrap(), r2.unwrap());
    assert_eq!(u1.id, u2.id);
    assert_eq!(a.identity.identities_of(u1.id).await.unwrap().len(), 1);

    // An identity moving away at the same time as a new identity signs in with the old address.
    let old = format!("race-{}@corp.test", Uuid::now_v7().simple());
    let new = format!("race-new-{}@other.test", Uuid::now_v7().simple());
    let first = login(&old);
    let alice = a.identity.upsert_from_login(&first).await.unwrap();
    let mut moved = first.clone();
    moved.email = Some(new);
    let newcomer = login(&old);
    let (r_move, r_new) = tokio::join!(
        a.identity.upsert_from_login(&moved),
        a.identity.upsert_from_login(&newcomer),
    );
    let (u_move, u_new) = (r_move.unwrap(), r_new.unwrap());
    assert_eq!(u_move.id, alice.id);
    let alice_ids = a.identity.identities_of(alice.id).await.unwrap();
    if u_new.id == alice.id {
        assert_eq!(alice_ids.len(), 2);
    } else {
        assert_eq!(alice_ids.len(), 1);
        assert_eq!(a.identity.identities_of(u_new.id).await.unwrap().len(), 1);
    }
}

/// Card MAIL-1, AUTH-6: use moves the end of a session, but never past its last day.
#[test]
fn a_session_has_a_last_day() {
    let day = time::Duration::days(1);
    let start = time::macros::datetime!(2026-01-01 10:00 UTC);
    assert_eq!(session_expiry(start, start), start + day * 30);
    assert_eq!(session_expiry(start, start + day * 50), start + day * 80);
    assert_eq!(session_expiry(start, start + day * 70), start + day * 90);
    // Used every 10 days, it ends on day 90.
    let mut end = session_expiry(start, start);
    let mut now = start;
    while now < end {
        end = session_expiry(start, now);
        now += day * 10;
    }
    assert_eq!(end, start + day * 90);
}

/// Moves the start of a session `days` into the past, its last use an hour, and its end 20 days
/// ahead, as the previous release left it.
fn aged(s: &mut Session, days: i64) {
    let now = crate::now();
    s.created_at = now - time::Duration::days(days);
    s.last_seen_at = now - time::Duration::hours(1);
    s.expires_at = now + time::Duration::days(20);
}

/// The Postgres text of the rule and [`SESSION_MAX_DAYS`] name the same last day.
#[test]
fn the_postgres_rule_has_the_same_last_day() {
    let days = format!("interval '{SESSION_MAX_DAYS} days'");
    assert!(postgres::SESSION_LIVES.contains(&days));
}

/// An app that `user` signed in to with the platform session `ps`.
struct SignedInApp {
    user: UserId,
    ps: Uuid,
    binding: app_sign_in::AppBinding,
    secret: String,
    pending: String,
}

impl SignedInApp {
    async fn new(store: &dyn IdentityStore, u: &User, ps: Uuid) -> Self {
        let binding = app_sign_in::AppBinding::live(u.home_tenant_id, crate::ids::NodeId::new());
        let code = || app_sign_in::NewAppCode {
            binding,
            user: u.id,
            platform_session: ps,
            state: "state".into(),
        };
        let first = store.create_app_code(code()).await.unwrap();
        let redeemed = store.redeem_app_code(&binding, &first, "state").await;
        let (_, secret) = redeemed.unwrap().unwrap();
        let pending = store.create_app_code(code()).await.unwrap();
        Self {
            user: u.id,
            ps,
            binding,
            secret,
            pending,
        }
    }

    /// Kimi review of MAIL-1, finding 1: whether each read that depends on the platform session
    /// still takes it: the app session, the sign-in identity, the list, a new code and (last,
    /// because it spends the code) an open code.
    async fn alive(&self, store: &dyn IdentityStore) -> [bool; 5] {
        let app = store
            .app_session(self.binding.tenant_id, &self.secret)
            .await
            .unwrap();
        let identity = store.session_identity(self.ps).await.unwrap();
        let listed = store.sessions_of(self.user).await.unwrap();
        let code = store
            .create_app_code(app_sign_in::NewAppCode {
                binding: self.binding,
                user: self.user,
                platform_session: self.ps,
                state: "state".into(),
            })
            .await;
        let redeemed = store
            .redeem_app_code(&self.binding, &self.pending, "state")
            .await
            .unwrap();
        [
            app.is_some(),
            identity.is_some(),
            !listed.is_empty(),
            code.is_ok(),
            redeemed.is_some(),
        ]
    }
}

#[tokio::test]
async fn memory_sessions_end_on_their_last_day() {
    let area = Arc::new(memory::MemoryArea::new(memory::MemoryDeps::default()));
    let store = memory::MemoryIdentityStore::new(area.clone());
    let u = store
        .upsert_from_login(&login("last-day@example.test"))
        .await
        .unwrap();
    let (s, secret) = store.create_session(u.id, None).await.unwrap();
    aged(
        &mut area.lock().sessions.get_mut(&s.id).unwrap().session,
        80,
    );
    let used = store.session_by_secret(&secret).await.unwrap();
    assert_eq!(used.expires_at, session_last_day(used.created_at));
    aged(
        &mut area.lock().sessions.get_mut(&s.id).unwrap().session,
        91,
    );
    assert_eq!(
        code(store.session_by_secret(&secret).await),
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn memory_nothing_outlives_the_last_day_of_its_session() {
    let area = Arc::new(memory::MemoryArea::new(memory::MemoryDeps::default()));
    let store = memory::MemoryIdentityStore::new(area.clone());
    let who = login("last-day-app@example.test");
    let u = store.upsert_from_login(&who).await.unwrap();
    for (days, alive) in [(80, true), (91, false)] {
        let (s, _) = store
            .create_session_signed_in(u.id, None, &who.issuer, &who.subject)
            .await
            .unwrap();
        let app = SignedInApp::new(&store, &u, s.id).await;
        aged(
            &mut area.lock().sessions.get_mut(&s.id).unwrap().session,
            days,
        );
        assert_eq!(app.alive(&store).await, [alive; 5], "day {days}");
        store.end_session(u.id, s.id).await.unwrap();
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_nothing_outlives_the_last_day_of_its_session(pool: sqlx::PgPool) {
    let a = postgres(pool.clone());
    let who = login("last-day-app@example.test");
    let u = a.identity.upsert_from_login(&who).await.unwrap();
    for (days, alive) in [(80, true), (91, false)] {
        let (mut s, _) = a
            .identity
            .create_session_signed_in(u.id, None, &who.issuer, &who.subject)
            .await
            .unwrap();
        let app = SignedInApp::new(&*a.identity, &u, s.id).await;
        aged(&mut s, days);
        let mut c = system(&pool).await;
        sqlx::query("update sessions set created_at = $2, expires_at = $3 where id = $1")
            .bind(s.id)
            .bind(s.created_at)
            .bind(s.expires_at)
            .execute(&mut *c)
            .await
            .unwrap();
        drop(c);
        // The check for email grants marks the session only when it lives.
        a.identity
            .bind_email_grants(u.id, s.id, true)
            .await
            .unwrap();
        let mut c = system(&pool).await;
        let checked: bool =
            sqlx::query_scalar("select bind_checked_at is not null from sessions where id = $1")
                .bind(s.id)
                .fetch_one(&mut *c)
                .await
                .unwrap();
        drop(c);
        assert_eq!(checked, alive, "day {days}");
        assert_eq!(app.alive(&*a.identity).await, [alive; 5], "day {days}");
        a.identity.end_session(u.id, s.id).await.unwrap();
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_sessions_end_on_their_last_day(pool: sqlx::PgPool) {
    let a = postgres(pool.clone());
    let u = user(&a, "last-day").await;
    let (s, secret) = a.identity.create_session(u.id, None).await.unwrap();
    let age = async |days: i64| {
        let mut s = s.clone();
        aged(&mut s, days);
        let mut c = system(&pool).await;
        sqlx::query(
            "update sessions set created_at = $2, last_seen_at = $3, expires_at = $4 where id = $1",
        )
        .bind(s.id)
        .bind(s.created_at)
        .bind(s.last_seen_at)
        .bind(s.expires_at)
        .execute(&mut *c)
        .await
        .unwrap();
    };
    age(80).await;
    let used = a.identity.session_by_secret(&secret).await.unwrap();
    assert_eq!(used.expires_at, session_last_day(used.created_at));
    age(91).await;
    assert_eq!(
        code(a.identity.session_by_secret(&secret).await),
        ErrorCode::NotFound
    );
}

/// A deleted user row is never linked to a new verified sign-in, and its email is free for the
/// new account.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_deleted_user_does_not_link(pool: sqlx::PgPool) {
    let a = postgres(pool.clone());
    let email = format!("deleted-{}@corp.test", Uuid::now_v7().simple());
    let alice = a.identity.upsert_from_login(&login(&email)).await.unwrap();
    let mut c = system(&pool).await;
    sqlx::query("update users set deleted_at = now() where id = $1")
        .bind(alice.id)
        .execute(&mut *c)
        .await
        .unwrap();
    drop(c);

    assert!(
        a.identity
            .find_verified_email(&email)
            .await
            .unwrap()
            .is_none()
    );
    let bob = a.identity.upsert_from_login(&login(&email)).await.unwrap();
    assert_ne!(bob.id, alice.id);
    assert!(bob.email_verified);
    assert_eq!(
        a.identity
            .find_verified_email(&email)
            .await
            .unwrap()
            .map(|u| u.id),
        Some(bob.id)
    );
    assert_eq!(a.identity.identities_of(bob.id).await.unwrap().len(), 1);
}

/// Waits until a statement of this test's database waits for a lock.
async fn wait_for_a_lock_wait(pool: &sqlx::PgPool) {
    for _ in 0..1000 {
        let waits: bool = sqlx::query_scalar(
            "select exists (select 1 from pg_stat_activity where datname = current_database() \
             and wait_event_type = 'Lock')",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waits {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("nothing waits for the lock");
}

/// While a transaction holds the user row lock and moves the identity's address away, a
/// concurrent sign-in with the old address waits for the lock and re-reads `holds_address!` on a
/// fresh snapshot, so it creates its own account instead of linking.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_link_waits_for_concurrent_email_move(pool: sqlx::PgPool) {
    let a = postgres(pool.clone());
    let old = format!("lock-race-{}@corp.test", Uuid::now_v7().simple());
    let new = format!("lock-moved-{}@other.test", Uuid::now_v7().simple());
    let alice = a.identity.upsert_from_login(&login(&old)).await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("select set_config('ruum.system', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("select 1 from users where id = $1 for no key update")
        .bind(alice.id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();

    let id = a.identity.clone();
    let newcomer = login(&old);
    let task = tokio::spawn(async move { id.upsert_from_login(&newcomer).await });

    wait_for_a_lock_wait(&pool).await;

    sqlx::query("update identities set email = $2 where user_id = $1")
        .bind(alice.id)
        .bind(&new)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let bob = task.await.unwrap().unwrap();
    assert_ne!(bob.id, alice.id);
    assert!(!bob.email_verified);
    assert_eq!(a.identity.identities_of(alice.id).await.unwrap().len(), 1);
    assert_eq!(a.identity.identities_of(bob.id).await.unwrap().len(), 1);
}

/// An account that gets the address while a first sign-in with it runs is found: the insert of the
/// new account meets the unique index, the sign-in starts again and links. The attempt that failed
/// leaves nothing behind.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_first_sign_in_starts_again_and_finds_the_holder(pool: sqlx::PgPool) {
    let a = postgres(pool.clone());
    let before = format!("before-{}@corp.test", Uuid::now_v7().simple());
    let shared = format!("shared-{}@corp.test", Uuid::now_v7().simple());
    let alice = a.identity.upsert_from_login(&login(&before)).await.unwrap();

    // Alice gets `shared` in a transaction that is still open: the sign-in does not see it.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("select set_config('ruum.system', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    for sql in [
        "update users set email = $2 where id = $1",
        "update identities set email = $2 where user_id = $1",
    ] {
        let done = sqlx::query(sql)
            .bind(alice.id)
            .bind(&shared)
            .execute(&mut *tx)
            .await
            .unwrap();
        assert_eq!(done.rows_affected(), 1);
    }
    let id = a.identity.clone();
    let second = login(&shared);
    let task = tokio::spawn(async move { id.upsert_from_login(&second).await });
    wait_for_a_lock_wait(&pool).await;
    tx.commit().await.unwrap();

    assert_eq!(task.await.unwrap().unwrap().id, alice.id);
    assert_eq!(a.identity.identities_of(alice.id).await.unwrap().len(), 2);
    assert_eq!(home_audit(&a, &alice, IDENTITY_LINKED).await.len(), 1);
    a.deliver().await;
    let to: Vec<String> = a.mailer.sent().into_iter().map(|m| m.to).collect();
    assert_eq!(to, vec![shared], "one notice for one link");
    let mut c = system(&pool).await;
    let accounts: (i64, i64) =
        sqlx::query_as("select (select count(*) from users), (select count(*) from tenants)")
            .fetch_one(&mut *c)
            .await
            .unwrap();
    assert_eq!(accounts, (1, 1));
}

/// A sign-in that brings another address for a known identity waits for a transaction that holds
/// the user row, as a link does, and then writes the new address.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_an_address_change_waits_for_the_user_row(pool: sqlx::PgPool) {
    let a = postgres(pool.clone());
    let first = login(&format!("holder-{}@corp.test", Uuid::now_v7().simple()));
    let alice = a.identity.upsert_from_login(&first).await.unwrap();
    let mut moved = first.clone();
    let new = format!("holder-moved-{}@other.test", Uuid::now_v7().simple());
    moved.email = Some(new.clone());

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("select set_config('ruum.system', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("select 1 from users where id = $1 for no key update")
        .bind(alice.id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let id = a.identity.clone();
    let task = tokio::spawn(async move { id.upsert_from_login(&moved).await });
    wait_for_a_lock_wait(&pool).await;
    tx.commit().await.unwrap();

    assert_eq!(task.await.unwrap().unwrap().id, alice.id);
    let ids = a.identity.identities_of(alice.id).await.unwrap();
    assert_eq!(ids[0].email, Some(new));
}

/// Card A-34: linking an extra identity requires a live session, spends the link flow once,
/// records an audit entry with client info, and sends an email notice. Linking the same identity
/// again is a no-op (`AlreadyMine`).
async fn explicit_identity_link_adds_identity_audits_and_notices(a: Area) {
    let first = login(&format!("link-{}@example.test", Uuid::now_v7().simple()));
    let u = a.identity.upsert_from_login(&first).await.unwrap();
    let (s, _) = a
        .identity
        .create_session_signed_in(u.id, None, &first.issuer, &first.subject)
        .await
        .unwrap();
    let (other_session, _) = a.identity.create_session(u.id, None).await.unwrap();
    assert!(
        a.identity
            .session_created_at(u.id, s.id)
            .await
            .unwrap()
            .is_some()
    );

    let state = secret::random_secret("");
    a.identity
        .create_identity_link_flow(NewIdentityLinkFlow {
            user: u.id,
            session: s.id,
            state: state.clone(),
            ttl_seconds: LINK_FLOW_SECONDS,
        })
        .await
        .unwrap();
    // Another session of the same user cannot spend this flow.
    assert!(
        !a.identity
            .consume_identity_link_flow(u.id, other_session.id, &state)
            .await
            .unwrap()
    );
    // The originating session spends it once; any replay fails.
    assert!(
        a.identity
            .consume_identity_link_flow(u.id, s.id, &state)
            .await
            .unwrap()
    );
    assert!(
        !a.identity
            .consume_identity_link_flow(u.id, s.id, &state)
            .await
            .unwrap()
    );

    let extra = login(&format!("second-{}@example.test", Uuid::now_v7().simple()));
    let client = crate::audit::events::ClientInfo {
        ip: Some("198.51.100.7".into()),
        user_agent: Some("RuumTest/1".into()),
    };
    let linked = a
        .identity
        .link_identity(u.id, s.id, &extra, &client)
        .await
        .unwrap();
    let linked_id = match linked {
        LinkIdentityOutcome::Linked(i) => i.id,
        LinkIdentityOutcome::AlreadyMine(i) => panic!("expected Linked, got AlreadyMine({i:?})"),
    };
    assert_eq!(a.identity.identities_of(u.id).await.unwrap().len(), 2);

    // Re-linking the same identity to the same user does not duplicate, audit, or mail again.
    let again = a
        .identity
        .link_identity(u.id, s.id, &extra, &client)
        .await
        .unwrap();
    assert!(matches!(again, LinkIdentityOutcome::AlreadyMine(i) if i.id == linked_id));
    assert_eq!(a.identity.identities_of(u.id).await.unwrap().len(), 2);

    let entries = home_audit(&a, &u, IDENTITY_LINKED).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].data["by"], "explicit_link");
    assert_eq!(entries[0].ip.as_deref(), Some("198.51.100.7"));
    assert_eq!(entries[0].user_agent.as_deref(), Some("RuumTest/1"));

    a.deliver().await;
    let sent = a.mailer.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].to, u.email);
    assert!(
        sent[0].body.contains("account settings"),
        "{}",
        sent[0].body
    );
    assert!(sent[0].body.contains("/account"), "{}", sent[0].body);
}

/// Card A-34: an identity belonging to another account is never moved and the error reveals
/// nothing about whose account it is; an unverified email stays unverified and never alters the
/// account's own email.
async fn explicit_identity_link_never_moves_another_accounts_identity_and_keeps_unverified_email(
    a: Area,
) {
    let alice_email = format!("alice-{}@example.test", Uuid::now_v7().simple());
    let bob_email = format!("bob-{}@example.test", Uuid::now_v7().simple());
    let alice = a
        .identity
        .upsert_from_login(&login(&alice_email))
        .await
        .unwrap();
    let mut bob_login = login(&bob_email);
    bob_login.name = Some("Bob Secretname".into());
    let bob = a.identity.upsert_from_login(&bob_login).await.unwrap();
    let (s, _) = a.identity.create_session(alice.id, None).await.unwrap();

    // Trying to link Bob's identity fails with Conflict and reveals nothing about Bob.
    let err = a
        .identity
        .link_identity(
            alice.id,
            s.id,
            &bob_login,
            &crate::audit::events::ClientInfo::default(),
        )
        .await
        .unwrap_err()
        .to_api();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert_eq!(err.hint.as_deref(), Some(IDENTITY_TAKEN_HINT));
    assert!(!err.message.contains(&bob_email), "{}", err.message);
    assert!(!err.message.contains("Bob"), "{}", err.message);
    assert!(
        !err.message.contains(&bob.id.to_string()),
        "{}",
        err.message
    );
    assert_eq!(a.identity.identities_of(alice.id).await.unwrap().len(), 1);
    assert_eq!(a.identity.identities_of(bob.id).await.unwrap().len(), 1);

    // An unverified email (even matching Bob's verified email) stays `email_verified: false` on
    // the new identity row and does not touch Alice's `users.email` or Bob's account.
    let mut unverified = login(&bob_email);
    unverified.email_verified = false;
    let out = a
        .identity
        .link_identity(
            alice.id,
            s.id,
            &unverified,
            &crate::audit::events::ClientInfo::default(),
        )
        .await
        .unwrap();
    let LinkIdentityOutcome::Linked(added) = out else {
        panic!("expected Linked");
    };
    assert!(!added.email_verified);
    assert_eq!(added.email.as_deref(), Some(bob_email.as_str()));
    let refreshed_alice = a.identity.get_user(alice.id).await.unwrap();
    assert_eq!(refreshed_alice.email, alice_email);
    assert!(refreshed_alice.email_verified);
    assert_eq!(a.identity.identities_of(bob.id).await.unwrap().len(), 1);
}

/// Card A-34: a session that ended meanwhile cannot spend a link flow, link an identity, or
/// remove an identity.
async fn explicit_identity_link_refuses_ended_session(a: Area) {
    let u = user(&a, "ended-link").await;
    let (s, _) = a.identity.create_session(u.id, None).await.unwrap();
    let state = secret::random_secret("");
    a.identity
        .create_identity_link_flow(NewIdentityLinkFlow {
            user: u.id,
            session: s.id,
            state: state.clone(),
            ttl_seconds: LINK_FLOW_SECONDS,
        })
        .await
        .unwrap();
    let extra = login(&format!("extra-{}@example.test", Uuid::now_v7().simple()));
    let added = match a
        .identity
        .link_identity(
            u.id,
            s.id,
            &extra,
            &crate::audit::events::ClientInfo::default(),
        )
        .await
        .unwrap()
    {
        LinkIdentityOutcome::Linked(i) => i,
        _ => panic!("expected Linked"),
    };
    a.identity.end_session(u.id, s.id).await.unwrap();

    assert!(
        !a.identity
            .consume_identity_link_flow(u.id, s.id, &state)
            .await
            .unwrap()
    );
    assert_eq!(
        code(
            a.identity
                .link_identity(
                    u.id,
                    s.id,
                    &login(&format!("late-{}@example.test", Uuid::now_v7().simple())),
                    &crate::audit::events::ClientInfo::default(),
                )
                .await
        ),
        ErrorCode::Unauthenticated
    );
    assert_eq!(
        code(
            a.identity
                .remove_identity(
                    u.id,
                    s.id,
                    added.id,
                    &crate::audit::events::ClientInfo::default(),
                )
                .await
        ),
        ErrorCode::Unauthenticated
    );
}

/// Card A-34: removing an identity works only while another remains (including under two
/// concurrent removals), refuses another user's identity with NotFound, clears
/// `sessions.identity_id`, writes `auth.identity_removed`, and sends an email notice.
async fn remove_identity_requires_another_remaining_including_concurrent_requests(a: Area) {
    let first = login(&format!("rem-{}@example.test", Uuid::now_v7().simple()));
    let u = a.identity.upsert_from_login(&first).await.unwrap();
    let other = user(&a, "other-rem").await;
    let other_id = a.identity.identities_of(other.id).await.unwrap()[0].id;
    let (s, _) = a
        .identity
        .create_session_signed_in(u.id, None, &first.issuer, &first.subject)
        .await
        .unwrap();
    let first_id = a.identity.identities_of(u.id).await.unwrap()[0].id;

    // Cannot remove the only identity.
    let err = a
        .identity
        .remove_identity(
            u.id,
            s.id,
            first_id,
            &crate::audit::events::ClientInfo::default(),
        )
        .await
        .unwrap_err()
        .to_api();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert_eq!(err.hint.as_deref(), Some(LAST_IDENTITY_HINT));

    // Another user's identity is NotFound.
    assert_eq!(
        code(
            a.identity
                .remove_identity(
                    u.id,
                    s.id,
                    other_id,
                    &crate::audit::events::ClientInfo::default(),
                )
                .await
        ),
        ErrorCode::NotFound
    );

    // Link a second identity, then remove the first (which this session signed in with).
    let second = login(&format!("rem2-{}@example.test", Uuid::now_v7().simple()));
    let second_id = match a
        .identity
        .link_identity(
            u.id,
            s.id,
            &second,
            &crate::audit::events::ClientInfo::default(),
        )
        .await
        .unwrap()
    {
        LinkIdentityOutcome::Linked(i) => i.id,
        _ => panic!("expected Linked"),
    };
    let client = crate::audit::events::ClientInfo {
        ip: Some("203.0.113.9".into()),
        user_agent: Some("RuumTest/2".into()),
    };
    a.identity
        .remove_identity(u.id, s.id, first_id, &client)
        .await
        .unwrap();
    assert_eq!(a.identity.identities_of(u.id).await.unwrap().len(), 1);
    assert!(a.identity.session_identity(s.id).await.unwrap().is_none());

    let entries = home_audit(&a, &u, IDENTITY_REMOVED).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].ip.as_deref(), Some("203.0.113.9"));
    assert_eq!(entries[0].user_agent.as_deref(), Some("RuumTest/2"));

    a.deliver().await;
    let removed_mails: Vec<_> = a
        .mailer
        .sent()
        .into_iter()
        .filter(|m| m.subject == "A way to sign in was removed from your Ruum account")
        .collect();
    assert!(!removed_mails.is_empty());

    // Link a third identity so the user has two again, then race two removals concurrently:
    // exactly one succeeds and one is refused with `last_identity`.
    let third = login(&format!("rem3-{}@example.test", Uuid::now_v7().simple()));
    let third_id = match a
        .identity
        .link_identity(
            u.id,
            s.id,
            &third,
            &crate::audit::events::ClientInfo::default(),
        )
        .await
        .unwrap()
    {
        LinkIdentityOutcome::Linked(i) => i.id,
        _ => panic!("expected Linked"),
    };
    let (r1, r2) = tokio::join!(
        a.identity.remove_identity(u.id, s.id, second_id, &client),
        a.identity.remove_identity(u.id, s.id, third_id, &client),
    );
    let results = [r1, r2];
    let ok_count = results.iter().filter(|r| r.is_ok()).count();
    let conflict_count = results
        .iter()
        .filter(|r| {
            matches!(
                r,
                Err(e) if e.to_api().code == ErrorCode::Conflict
                    && e.to_api().hint.as_deref() == Some(LAST_IDENTITY_HINT)
            )
        })
        .count();
    assert_eq!((ok_count, conflict_count), (1, 1));
    assert_eq!(a.identity.identities_of(u.id).await.unwrap().len(), 1);
}

/// Card A-34: per-user rate limits bound both link starts and identity removals (including
/// probes with unknown IDs).
async fn identity_change_rate_limits_apply_per_user(a: Area) {
    let u = user(&a, "rate-id").await;
    let (s, _) = a.identity.create_session(u.id, None).await.unwrap();
    for _ in 0..crate::mailing::IDENTITY_LINK_PER_USER {
        a.identity
            .create_identity_link_flow(NewIdentityLinkFlow {
                user: u.id,
                session: s.id,
                state: secret::random_secret(""),
                ttl_seconds: LINK_FLOW_SECONDS,
            })
            .await
            .unwrap();
    }
    assert_eq!(
        code(
            a.identity
                .create_identity_link_flow(NewIdentityLinkFlow {
                    user: u.id,
                    session: s.id,
                    state: secret::random_secret(""),
                    ttl_seconds: LINK_FLOW_SECONDS,
                })
                .await
        ),
        ErrorCode::RateLimited
    );

    for _ in 0..crate::mailing::IDENTITY_REMOVE_PER_USER {
        assert_eq!(
            code(
                a.identity
                    .remove_identity(
                        u.id,
                        s.id,
                        Uuid::now_v7(),
                        &crate::audit::events::ClientInfo::default(),
                    )
                    .await
            ),
            ErrorCode::NotFound
        );
    }
    assert_eq!(
        code(
            a.identity
                .remove_identity(
                    u.id,
                    s.id,
                    Uuid::now_v7(),
                    &crate::audit::events::ClientInfo::default(),
                )
                .await
        ),
        ErrorCode::RateLimited
    );
}

/// Card A-34: refused removals of the session `old`, which is not fresh, do not count for the person:
/// a fresh session can still remove `extra`.
async fn an_old_session_uses_up_no_removals(a: &Area, u: &User, old: &Session, extra: &Identity) {
    for _ in 0..=crate::mailing::IDENTITY_REMOVE_PER_USER {
        let refused = a
            .identity
            .remove_identity(u.id, old.id, extra.id, &Default::default())
            .await;
        assert_eq!(code(refused), ErrorCode::PermissionDenied);
    }
    let first = a.identity.identities_of(u.id).await.unwrap().remove(0);
    assert_ne!(first.id, extra.id);
    let (fresh, _) = a
        .identity
        .create_session_signed_in(u.id, None, &first.issuer, &first.subject)
        .await
        .unwrap();
    a.identity
        .remove_identity(u.id, fresh.id, extra.id, &Default::default())
        .await
        .unwrap();
}

/// Links `who` to `u` on purpose, from the session `s`, and returns the identity.
async fn link(a: &Area, u: &User, s: &Session, who: &VerifiedLogin) -> Identity {
    match a
        .identity
        .link_identity(u.id, s.id, who, &Default::default())
        .await
        .unwrap()
    {
        LinkIdentityOutcome::Linked(i) => i,
        LinkIdentityOutcome::AlreadyMine(i) => panic!("already linked: {i:?}"),
    }
}

/// A web session of `u` that began with `who`.
async fn signed_in(a: &Area, u: &User, who: &VerifiedLogin) -> Session {
    a.identity
        .create_session_signed_in(u.id, None, &who.issuer, &who.subject)
        .await
        .unwrap()
        .0
}

fn hint(e: Error) -> String {
    e.to_api().hint.unwrap_or_default()
}

/// Card A-34: a removal ends the sessions that began with the removed identity, and those that
/// nobody can tell, but not the one that asks nor one of another identity. The notice goes to the
/// addresses from before the removal, also to the removed one.
async fn a_removal_ends_the_sessions_of_the_identity(a: Area) {
    let first = login(&format!("stolen-{}@example.test", Uuid::now_v7().simple()));
    let u = a.identity.upsert_from_login(&first).await.unwrap();
    let asks = signed_in(&a, &u, &first).await;
    let second = login(&format!("kept-{}@example.test", Uuid::now_v7().simple()));
    link(&a, &u, &asks, &second).await;
    a.deliver().await;
    // The link told the address of before it, not the new one.
    let to: Vec<String> = a.mailer.sent().into_iter().map(|m| m.to).collect();
    assert_eq!(to, vec![u.email.clone()]);

    let stolen = signed_in(&a, &u, &first).await;
    let kept = signed_in(&a, &u, &second).await;
    let (unknown, _) = a.identity.create_session(u.id, None).await.unwrap();
    let stranger = user(&a, "stranger").await;
    let (theirs, _) = a.identity.create_session(stranger.id, None).await.unwrap();
    let removed = a.identity.identities_of(u.id).await.unwrap()[0].id;
    a.identity
        .remove_identity(u.id, asks.id, removed, &Default::default())
        .await
        .unwrap();

    let mut live: Vec<Uuid> = a
        .identity
        .sessions_of(u.id)
        .await
        .unwrap()
        .iter()
        .map(|s| s.id)
        .collect();
    live.sort();
    let mut expected = vec![asks.id, kept.id];
    expected.sort();
    assert_eq!(live, expected, "ended: {} and {}", stolen.id, unknown.id);
    assert_eq!(
        a.identity.sessions_of(stranger.id).await.unwrap()[0].id,
        theirs.id
    );
    let entries = home_audit(&a, &u, IDENTITY_REMOVED).await;
    assert_eq!(entries[0].data["sessions_ended"], 2);

    a.deliver().await;
    let mut to: Vec<String> = a.mailer.sent().into_iter().skip(1).map(|m| m.to).collect();
    to.sort();
    let mut expected = vec![first.email.unwrap(), second.email.unwrap()];
    expected.sort();
    assert_eq!(to, expected);
}

/// Card A-34: a removed identity gets an account of its own at its next sign-in, also while the
/// account that removed it still holds the same verified address. The person can add it again
/// before that.
async fn a_removed_identity_does_not_come_back_by_itself(a: Area) {
    let email = format!("same-{}@example.test", Uuid::now_v7().simple());
    let (google, passkey) = (login(&email), login(&email));
    let u = a.identity.upsert_from_login(&google).await.unwrap();
    assert_eq!(
        a.identity.upsert_from_login(&passkey).await.unwrap().id,
        u.id
    );
    let s = signed_in(&a, &u, &passkey).await;
    let id_of = async |who: &VerifiedLogin| {
        let ids = a.identity.identities_of(u.id).await.unwrap();
        ids.into_iter()
            .find(|i| i.subject == who.subject)
            .unwrap()
            .id
    };
    let remove = async |id: Uuid| {
        a.identity
            .remove_identity(u.id, s.id, id, &Default::default())
            .await
            .unwrap();
    };
    // Removed and added again on purpose: it is a way to sign in as before.
    remove(id_of(&google).await).await;
    link(&a, &u, &s, &google).await;
    assert_eq!(
        a.identity.upsert_from_login(&google).await.unwrap().id,
        u.id
    );

    remove(id_of(&google).await).await;
    let links = home_audit(&a, &u, IDENTITY_LINKED).await.len();
    let other = a.identity.upsert_from_login(&google).await.unwrap();
    assert_ne!(other.id, u.id);
    assert_ne!(other.home_tenant_id, u.home_tenant_id);
    assert!(
        !other.email_verified,
        "the address is still the first account's"
    );
    assert_eq!(
        a.identity.upsert_from_login(&google).await.unwrap().id,
        other.id
    );
    assert_eq!(a.identity.identities_of(u.id).await.unwrap().len(), 1);
    assert_eq!(home_audit(&a, &u, IDENTITY_LINKED).await.len(), links);
    // Another new identity with the address links as before.
    let third = login(&email);
    assert_eq!(a.identity.upsert_from_login(&third).await.unwrap().id, u.id);
}

/// Card A-34: after the identity with the account's address is gone, the account does not hold the
/// address any more. Somebody else who signs in with it does not join the account.
async fn an_account_without_the_identity_of_its_address_does_not_hold_it(a: Area) {
    let first = login(&format!("gone-{}@example.test", Uuid::now_v7().simple()));
    let u = a.identity.upsert_from_login(&first).await.unwrap();
    let s = signed_in(&a, &u, &first).await;
    let new_address = format!("other-{}@example.test", Uuid::now_v7().simple());
    link(&a, &u, &s, &login(&new_address)).await;
    // An added address is not the account's address: nobody finds the account by it.
    let after = a.identity.get_user(u.id).await.unwrap();
    assert_eq!(
        (after.email.as_str(), after.email_verified),
        (u.email.as_str(), true)
    );
    assert!(
        a.identity
            .find_verified_email(&new_address)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        a.identity
            .find_verified_email(&u.email)
            .await
            .unwrap()
            .map(|f| f.id),
        Some(u.id)
    );

    let removed = a.identity.identities_of(u.id).await.unwrap()[0].id;
    a.identity
        .remove_identity(u.id, s.id, removed, &Default::default())
        .await
        .unwrap();
    assert!(
        a.identity
            .find_verified_email(&u.email)
            .await
            .unwrap()
            .is_none()
    );
    let somebody = a
        .identity
        .upsert_from_login(&login(&u.email))
        .await
        .unwrap();
    assert_ne!(somebody.id, u.id);
    assert_eq!(a.identity.identities_of(u.id).await.unwrap().len(), 1);
}

/// Card A-34: two sessions that each remove the way of the other at the same time end with one way
/// to sign in and one session.
async fn two_sessions_cannot_remove_each_others_way(a: Area) {
    for _ in 0..5 {
        let first = login(&format!("both-{}@example.test", Uuid::now_v7().simple()));
        let u = a.identity.upsert_from_login(&first).await.unwrap();
        let s1 = signed_in(&a, &u, &first).await;
        let second = login(&format!("both2-{}@example.test", Uuid::now_v7().simple()));
        let id2 = link(&a, &u, &s1, &second).await.id;
        let id1 = a.identity.identities_of(u.id).await.unwrap()[0].id;
        let s2 = signed_in(&a, &u, &second).await;
        let client = crate::audit::events::ClientInfo::default();
        let (r1, r2) = tokio::join!(
            a.identity.remove_identity(u.id, s1.id, id2, &client),
            a.identity.remove_identity(u.id, s2.id, id1, &client),
        );
        assert!(r1.is_ok() != r2.is_ok(), "{r1:?} {r2:?}");
        let lost = r1.err().or(r2.err()).unwrap();
        assert_eq!(lost.to_api().code, ErrorCode::Unauthenticated, "{lost:?}");
        assert_eq!(a.identity.identities_of(u.id).await.unwrap().len(), 1);
        assert_eq!(a.identity.sessions_of(u.id).await.unwrap().len(), 1);
    }
}

/// Card A-34: an identity counts as the way that remains only when a sign-in of the last 10
/// minutes showed that it works: the one of the session that asks, or the link of the identity.
/// `age` makes the links of a user an hour old.
async fn a_removal_needs_another_way_that_works(a: &Area, age: impl AsyncFn(UserId)) {
    let first = login(&format!("works-{}@example.test", Uuid::now_v7().simple()));
    let u = a.identity.upsert_from_login(&first).await.unwrap();
    let s1 = signed_in(a, &u, &first).await;
    let second = login(&format!("off-{}@example.test", Uuid::now_v7().simple()));
    let id2 = link(a, &u, &s1, &second).await.id;
    let id1 = a.identity.identities_of(u.id).await.unwrap()[0].id;
    age(u.id).await;
    let (unknown, _) = a.identity.create_session(u.id, None).await.unwrap();
    let client = crate::audit::events::ClientInfo::default();
    // Nothing shows that the second one still works, or that either does.
    for (session, id) in [(s1.id, id1), (unknown.id, id1), (unknown.id, id2)] {
        let e = a
            .identity
            .remove_identity(u.id, session, id, &client)
            .await
            .unwrap_err();
        assert_eq!(e.to_api().code, ErrorCode::PermissionDenied);
        assert_eq!(hint(e), OTHER_SIGN_IN_HINT);
    }
    assert_eq!(a.identity.identities_of(u.id).await.unwrap().len(), 2);
    assert_eq!(a.identity.sessions_of(u.id).await.unwrap().len(), 2);
    // A session that began with the second one shows it.
    let s2 = signed_in(a, &u, &second).await;
    a.identity
        .remove_identity(u.id, s2.id, id1, &client)
        .await
        .unwrap();
    assert_eq!(a.identity.identities_of(u.id).await.unwrap()[0].id, id2);
}

#[tokio::test]
async fn memory_a_removal_needs_another_way_that_works() {
    let (a, area) = memory_with_area();
    a_removal_needs_another_way_that_works(&a, async |user| {
        for i in area.lock().identities.iter_mut() {
            if i.user_id == user {
                i.linked_at -= time::Duration::hours(1);
            }
        }
    })
    .await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_removal_needs_another_way_that_works(pool: sqlx::PgPool) {
    let a = postgres(pool.clone());
    a_removal_needs_another_way_that_works(&a, async |user| {
        let mut c = system(&pool).await;
        sqlx::query(
            "update identities set linked_at = linked_at - interval '1 hour' where user_id = $1",
        )
        .bind(user)
        .execute(&mut *c)
        .await
        .unwrap();
    })
    .await;
}

/// Card A-34: a sign-in that runs next to the removal of its identity never leaves a session: the
/// removal waits for the session that is being written, and ends it; and a session that is written
/// after the removal finds no identity.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_removal_finds_the_session_of_a_sign_in_that_runs(pool: sqlx::PgPool) {
    let a = postgres(pool.clone());
    let first = login("runs@example.test");
    let u = a.identity.upsert_from_login(&first).await.unwrap();
    let s = signed_in(&a, &u, &first).await;
    let second = login("runs-second@example.test");
    let id2 = link(&a, &u, &s, &second).await.id;
    let begin = async || {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("select set_config('ruum.system', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    };

    // The sign-in wrote its session, but did not commit.
    let mut tx = begin().await;
    let running = Uuid::now_v7();
    sqlx::query(
        "insert into sessions (id, tenant_id, user_id, secret_hash, expires_at, identity_id) \
         values ($1, $2, $3, $4, now() + interval '1 day', $5)",
    )
    .bind(running)
    .bind(u.home_tenant_id)
    .bind(u.id)
    .bind(vec![7u8; 32])
    .bind(id2)
    .execute(&mut *tx)
    .await
    .unwrap();
    let store = a.identity.clone();
    let (user, session) = (u.id, s.id);
    let task = tokio::spawn(async move {
        store
            .remove_identity(user, session, id2, &Default::default())
            .await
    });
    wait_for_a_lock_wait(&pool).await;
    tx.commit().await.unwrap();
    task.await.unwrap().unwrap();
    let live = a.identity.sessions_of(u.id).await.unwrap();
    assert_eq!(live.iter().map(|s| s.id).collect::<Vec<_>>(), vec![s.id]);

    // The removal deleted the identity, but did not commit.
    let id3 = link(&a, &u, &s, &second).await.id;
    let mut tx = begin().await;
    sqlx::query("delete from identities where id = $1")
        .bind(id3)
        .execute(&mut *tx)
        .await
        .unwrap();
    let store = a.identity.clone();
    let task = tokio::spawn(async move {
        store
            .create_session_signed_in(user, None, &second.issuer, &second.subject)
            .await
    });
    wait_for_a_lock_wait(&pool).await;
    tx.commit().await.unwrap();
    assert_eq!(code(task.await.unwrap()), ErrorCode::Unauthenticated);
    assert_eq!(a.identity.sessions_of(u.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn memory_identity_changes_need_a_fresh_sign_in() {
    let (a, area) = memory_with_area();
    let u = user(&a, "fresh-mem").await;
    let (s, _) = a.identity.create_session(u.id, None).await.unwrap();
    let extra = match a
        .identity
        .link_identity(
            u.id,
            s.id,
            &login("fresh-extra@example.test"),
            &crate::audit::events::ClientInfo::default(),
        )
        .await
        .unwrap()
    {
        LinkIdentityOutcome::Linked(i) => i,
        _ => panic!("expected Linked"),
    };
    // Age the session past LINK_SIGN_IN_MINUTES (10 minutes).
    area.lock()
        .sessions
        .get_mut(&s.id)
        .unwrap()
        .session
        .created_at = crate::now() - time::Duration::minutes(LINK_SIGN_IN_MINUTES + 1);
    let link_err = a
        .identity
        .create_identity_link_flow(NewIdentityLinkFlow {
            user: u.id,
            session: s.id,
            state: secret::random_secret(""),
            ttl_seconds: LINK_FLOW_SECONDS,
        })
        .await
        .unwrap_err()
        .to_api();
    assert_eq!(link_err.code, ErrorCode::PermissionDenied);
    assert_eq!(link_err.hint.as_deref(), Some(FRESH_SIGN_IN_HINT));

    let rem_err = a
        .identity
        .remove_identity(
            u.id,
            s.id,
            extra.id,
            &crate::audit::events::ClientInfo::default(),
        )
        .await
        .unwrap_err()
        .to_api();
    assert_eq!(rem_err.code, ErrorCode::PermissionDenied);
    assert_eq!(rem_err.hint.as_deref(), Some(FRESH_SIGN_IN_HINT));
    an_old_session_uses_up_no_removals(&a, &u, &s, &extra).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_identity_changes_need_a_fresh_sign_in(pool: sqlx::PgPool) {
    let a = postgres(pool.clone());
    let u = user(&a, "fresh-pg").await;
    let (s, _) = a.identity.create_session(u.id, None).await.unwrap();
    let extra = match a
        .identity
        .link_identity(
            u.id,
            s.id,
            &login("fresh-pg-extra@example.test"),
            &crate::audit::events::ClientInfo::default(),
        )
        .await
        .unwrap()
    {
        LinkIdentityOutcome::Linked(i) => i,
        _ => panic!("expected Linked"),
    };
    let mut c = system(&pool).await;
    sqlx::query("update sessions set created_at = now() - interval '11 minutes' where id = $1")
        .bind(s.id)
        .execute(&mut *c)
        .await
        .unwrap();
    drop(c);

    let link_err = a
        .identity
        .create_identity_link_flow(NewIdentityLinkFlow {
            user: u.id,
            session: s.id,
            state: secret::random_secret(""),
            ttl_seconds: LINK_FLOW_SECONDS,
        })
        .await
        .unwrap_err()
        .to_api();
    assert_eq!(link_err.code, ErrorCode::PermissionDenied);
    assert_eq!(link_err.hint.as_deref(), Some(FRESH_SIGN_IN_HINT));

    let rem_err = a
        .identity
        .remove_identity(
            u.id,
            s.id,
            extra.id,
            &crate::audit::events::ClientInfo::default(),
        )
        .await
        .unwrap_err()
        .to_api();
    assert_eq!(rem_err.code, ErrorCode::PermissionDenied);
    assert_eq!(rem_err.hint.as_deref(), Some(FRESH_SIGN_IN_HINT));
    an_old_session_uses_up_no_removals(&a, &u, &s, &extra).await;
}

crate::conformance!(
    a_linked_identity_is_audited_and_noticed,
    a_new_identity_links_only_while_the_account_holds_the_address,
    concurrent_sign_ins_stay_consistent,
    login_makes_a_user_with_a_personal_tenant,
    only_a_verified_email_links_identities,
    sessions_start_find_and_end,
    app_passwords_are_the_user_in_one_tenant,
    the_token_issuer_signs_what_it_verifies,
    preferences_belong_to_one_user,
    sessions_keep_their_sign_in_identity,
    a_personal_space_is_named_with_the_plain_name,
    explicit_identity_link_adds_identity_audits_and_notices,
    explicit_identity_link_never_moves_another_accounts_identity_and_keeps_unverified_email,
    explicit_identity_link_refuses_ended_session,
    remove_identity_requires_another_remaining_including_concurrent_requests,
    identity_change_rate_limits_apply_per_user,
    a_removal_ends_the_sessions_of_the_identity,
    a_removed_identity_does_not_come_back_by_itself,
    an_account_without_the_identity_of_its_address_does_not_hold_it,
    two_sessions_cannot_remove_each_others_way,
);

mod idempotency_tests {
    use super::super::idempotency::*;
    use crate::ids::TenantId;

    fn key(t: TenantId) -> KeyRef {
        KeyRef {
            tenant: t,
            actor: uuid::Uuid::now_v7(),
            key: "key-12345678".into(),
        }
    }

    async fn replay_and_reuse(store: &dyn IdempotencyStore, tenant: TenantId) {
        let k = key(tenant);
        let h1 = request_hash("POST", "/v1/x", None, b"{}");
        let h2 = request_hash("POST", "/v1/x", None, b"{\"a\":1}");
        assert_eq!(
            store.begin(&k, "POST", "/v1/x", h1).await.unwrap(),
            Begin::Fresh
        );
        // While the first request runs.
        assert!(store.begin(&k, "POST", "/v1/x", h1).await.is_err());
        let resp = StoredResponse {
            status: 201,
            headers: vec![("content-type".into(), "application/json".into())],
            body: b"{\"id\":1}".to_vec(),
        };
        store.finish(&k, &resp).await.unwrap();
        assert_eq!(
            store.begin(&k, "POST", "/v1/x", h1).await.unwrap(),
            Begin::Replay(resp)
        );
        let e = store.begin(&k, "POST", "/v1/x", h2).await.unwrap_err();
        assert_eq!(
            e.to_api().code,
            crate::error::ErrorCode::IdempotencyKeyReused
        );
        // A server error gives the key up.
        let k2 = key(tenant);
        store.begin(&k2, "POST", "/v1/x", h1).await.unwrap();
        store.abandon(&k2).await.unwrap();
        assert_eq!(
            store.begin(&k2, "POST", "/v1/x", h1).await.unwrap(),
            Begin::Fresh
        );
        assert!(check_key("short").is_err());
        assert!(check_key("a-good-key-1234").is_ok());
    }

    #[tokio::test]
    async fn memory_store() {
        replay_and_reuse(&MemoryIdempotencyStore::default(), TenantId::new()).await;
    }

    /// Card G-3d (backlog T-267 item 1): a key claimed with `begin_kept` is kept for the time
    /// given, not 24 hours; once it expires, the key is free again. The store's test clock moves
    /// the time (backlog T-282), so the test does not depend on the wall clock.
    #[tokio::test]
    async fn memory_store_keeps_a_short_claim_short() {
        let store = MemoryIdempotencyStore::default();
        let k = key(TenantId::new());
        let plain = key(k.tenant);
        let h = request_hash("POST", "/x", None, b"t");
        let keep = time::Duration::seconds(300);
        assert_eq!(
            store.begin_kept(&k, "POST", "/x", h, keep).await.unwrap(),
            Begin::Fresh
        );
        assert_eq!(
            store.begin(&plain, "POST", "/x", h).await.unwrap(),
            Begin::Fresh
        );
        assert!(store.begin_kept(&k, "POST", "/x", h, keep).await.is_err());
        // Just before the end of its time the short claim is still taken.
        store.advance(time::Duration::seconds(299));
        assert!(store.begin_kept(&k, "POST", "/x", h, keep).await.is_err());
        // After it, the key is free again, also for another request.
        store.advance(time::Duration::seconds(2));
        let other = request_hash("POST", "/x", None, b"other");
        assert_eq!(
            store
                .begin_kept(&k, "POST", "/x", other, keep)
                .await
                .unwrap(),
            Begin::Fresh
        );
        // A plain claim keeps its key for KEY_HOURS, far past the short claim's time.
        assert!(store.begin(&plain, "POST", "/x", other).await.is_err());
    }

    /// Card G-3d (backlog T-267 item 1): the row of a short claim expires after the time
    /// given; a plain `begin` still keeps its key for `KEY_HOURS`.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_store_keeps_a_short_claim_short(pool: sqlx::PgPool) {
        let a = super::postgres(pool.clone());
        let u = super::user(&a, "idem-short").await;
        let store = super::super::postgres::PgIdempotencyStore::new(pool.clone());
        let short = KeyRef {
            tenant: u.home_tenant_id,
            actor: u.id.0,
            key: "runtime-call-done:short".into(),
        };
        let long = KeyRef {
            key: "a-plain-key-0001".into(),
            ..short.clone()
        };
        let h = request_hash("POST", "/x", None, b"t");
        assert_eq!(
            store
                .begin_kept(&short, "POST", "/x", h, time::Duration::seconds(300))
                .await
                .unwrap(),
            Begin::Fresh
        );
        assert_eq!(
            store.begin(&long, "POST", "/x", h).await.unwrap(),
            Begin::Fresh
        );
        let mut conn = pool.acquire().await.unwrap();
        sqlx::query("select set_config('ruum.system', 'on', false)")
            .execute(&mut *conn)
            .await
            .unwrap();
        let left = |key: &'static str| {
            sqlx::query_scalar::<_, f64>(
                "select extract(epoch from expires_at - now())::float8 from idempotency_keys \
                 where key = $1",
            )
            .bind(key)
        };
        let short_left = left("runtime-call-done:short")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert!((290.0..=300.0).contains(&short_left), "{short_left}");
        let long_left = left("a-plain-key-0001")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        let day = (KEY_HOURS * 3600) as f64;
        assert!((day - 10.0..=day).contains(&long_left), "{long_left}");
        // The short claim is still taken while it lives.
        assert!(
            store
                .begin_kept(&short, "POST", "/x", h, time::Duration::seconds(300))
                .await
                .is_err()
        );
        // The delete (backlog T-282): both rows move into the past (the test clock), then a new
        // claim of the short key deletes its expired row and claims the key again, also for
        // another request; the delete takes only that key's row.
        sqlx::query(
            "update idempotency_keys set expires_at = now() - interval '1 second' \
             where key = any($1)",
        )
        .bind(vec!["runtime-call-done:short", "a-plain-key-0001"])
        .execute(&mut *conn)
        .await
        .unwrap();
        let other = request_hash("POST", "/x", None, b"other");
        assert_eq!(
            store
                .begin_kept(&short, "POST", "/x", other, time::Duration::seconds(300))
                .await
                .unwrap(),
            Begin::Fresh
        );
        let rows = |key: &'static str| {
            sqlx::query_as::<_, (Vec<u8>, f64)>(
                "select request_hash, extract(epoch from expires_at - now())::float8 \
                 from idempotency_keys where key = $1",
            )
            .bind(key)
        };
        let short_rows = rows("runtime-call-done:short")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
        assert_eq!(short_rows.len(), 1, "{short_rows:?}");
        assert_eq!(
            short_rows[0].0,
            other.to_vec(),
            "the old row was not deleted"
        );
        assert!((290.0..=300.0).contains(&short_rows[0].1), "{short_rows:?}");
        let long_rows = rows("a-plain-key-0001")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
        assert_eq!(long_rows.len(), 1, "another key's expired row was deleted");
        assert_eq!(long_rows[0].0, h.to_vec());
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_store(pool: sqlx::PgPool) {
        let a = super::postgres(pool.clone());
        let u = super::user(&a, "idem").await;
        let store = super::super::postgres::PgIdempotencyStore::new(pool);
        replay_and_reuse(&store, u.home_tenant_id).await;
    }

    /// The row of a `createAgentKey` answer holds no `ruum_agent_` secret (decision 0001-7).
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_store_keeps_no_agent_key(pool: sqlx::PgPool) {
        let a = super::postgres(pool.clone());
        let u = super::user(&a, "idem-secret").await;
        let store = super::super::postgres::PgIdempotencyStore::new(pool.clone());
        let k = KeyRef {
            tenant: u.home_tenant_id,
            actor: u.id.0,
            key: "create-key-0001".into(),
        };
        let h = request_hash("POST", "/v1/agents/x/keys", None, b"{}");
        assert_eq!(
            store
                .begin(&k, "POST", "/v1/agents/x/keys", h)
                .await
                .unwrap(),
            Begin::Fresh
        );
        let secret = crate::identity::secret::random_secret(crate::agents::API_KEY_PREFIX);
        let body = format!(r#"{{"id":"k","prefix":"ruum_agent_abcd","secret":"{secret}"}}"#);
        store
            .finish(
                &k,
                &StoredResponse {
                    status: 201,
                    headers: vec![("content-type".into(), "application/json".into())],
                    body: body.into_bytes(),
                },
            )
            .await
            .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        sqlx::query("select set_config('ruum.system', 'on', false)")
            .execute(&mut *conn)
            .await
            .unwrap();
        let (stored, status): (Vec<u8>, i16) = sqlx::query_as(
            "select response_body, status_code from idempotency_keys where key = $1",
        )
        .bind("create-key-0001")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        assert_eq!(status, 409);
        assert!(!String::from_utf8_lossy(&stored).contains("ruum_agent_"));
        let Begin::Replay(r) = store
            .begin(&k, "POST", "/v1/agents/x/keys", h)
            .await
            .unwrap()
        else {
            panic!("expected a replay");
        };
        assert_eq!(r.status, 409);
        assert!(!String::from_utf8_lossy(&r.body).contains(&secret));
    }

    /// Card IDEMP-1 (WEB-2, AUTH-8): the trigger of migration 0076 keeps the rows of a tenant's
    /// database, OAuth codes and large answers out of the table, also when a server of the
    /// previous release writes them. The key stays taken.
    #[sqlx::test(migrations = "../../migrations")]
    async fn the_table_keeps_no_answer_of_the_previous_release(pool: sqlx::PgPool) {
        let a = super::postgres(pool.clone());
        let u = super::user(&a, "idem-old").await;
        let query = format!("/v1/databases/{}/query", uuid::Uuid::now_v7());
        let large = "x".repeat(MAX_STORED_BODY + 1);
        let limit = "x".repeat(MAX_STORED_BODY);
        // Path, status, body, and whether the answer is kept.
        let answers: Vec<(&str, i16, &str, bool)> = vec![
            (
                query.as_str(),
                200,
                r#"{"rows":[["Rosa canina"]],"row_count":1}"#,
                false,
            ),
            (
                query.as_str(),
                200,
                r#"{"rows":[],"rows_affected":2}"#,
                true,
            ),
            (
                query.as_str(),
                400,
                r#"{"error":{"message":"bad value Rosa"}}"#,
                false,
            ),
            (query.as_str(), 200, "Rosa is not JSON", false),
            (
                "/v1/oauth/consent",
                200,
                r#"{"redirect_to":"http://127.0.0.1/cb?code=Rosa"}"#,
                false,
            ),
            ("/v1/oauth/consent", 422, r#"{"error":{}}"#, true),
            ("/v1/nodes", 201, r#"{"rows":[["Rosa"]]}"#, true),
            ("/v1/nodes", 201, limit.as_str(), true),
            ("/v1/nodes", 201, large.as_str(), false),
        ];
        let mut conn = pool.acquire().await.unwrap();
        sqlx::query("select set_config('ruum.system', 'on', false)")
            .execute(&mut *conn)
            .await
            .unwrap();
        for (i, (path, status, body, kept)) in answers.iter().enumerate() {
            let key = format!("old-key-{i}");
            sqlx::query(
                "insert into idempotency_keys (tenant_id, actor, key, method, path, \
                 request_hash, expires_at) values ($1, $2, $3, 'POST', $4, '\\x00', \
                 now() + interval '1 day')",
            )
            .bind(u.home_tenant_id)
            .bind(u.id)
            .bind(&key)
            .bind(path)
            .execute(&mut *conn)
            .await
            .unwrap();
            // As the previous release writes it.
            let (got_status, got): (i16, Vec<u8>) = sqlx::query_as(
                "update idempotency_keys set status_code = $2, response_body = $3, \
                 response_headers = '[]' where key = $1 returning status_code, response_body",
            )
            .bind(&key)
            .bind(status)
            .bind(body.as_bytes())
            .fetch_one(&mut *conn)
            .await
            .unwrap();
            let got = String::from_utf8(got).unwrap();
            let label = format!("{path} {status} {i}");
            if *kept {
                assert_eq!((got_status, got.as_str()), (*status, *body), "{label}");
            } else {
                assert_eq!(got_status, 409, "{label}");
                assert!(!got.contains("Rosa") && got.len() < 1024, "{label}: {got}");
                let v: serde_json::Value = serde_json::from_str(&got).unwrap();
                assert_eq!(v["error"]["code"], "conflict", "{label}");
            }
        }
    }

    /// The step before a rollback within a day (docs/STEP3.md, "A rollback within a day"): one
    /// statement sends the answers from before migration 0076 through its trigger, so an old
    /// server has no rows and no code to give out. The keys stay taken.
    #[sqlx::test(migrations = "../../migrations")]
    async fn the_step_before_a_rollback_withholds_old_answers(pool: sqlx::PgPool) {
        let step3 = include_str!("../../../../docs/STEP3.md");
        let step = "update idempotency_keys set response_body = response_body where response_body is not null";
        assert!(step3.contains(step), "docs/STEP3.md has another statement");
        let a = super::postgres(pool.clone());
        let u = super::user(&a, "idem-back").await;
        let mut conn = pool.acquire().await.unwrap();
        for sql in [
            "select set_config('ruum.system', 'on', false)",
            "alter table idempotency_keys disable trigger idempotency_keys_answer",
        ] {
            sqlx::query(sql).execute(&mut *conn).await.unwrap();
        }
        let query = format!("/v1/databases/{}/query", uuid::Uuid::now_v7());
        for (key, path, body) in [
            ("back-key-rows", query.as_str(), r#"{"rows":[["Rosa"]]}"#),
            (
                "back-key-code",
                "/v1/oauth/consent",
                r#"{"redirect_to":"x?code=Rosa"}"#,
            ),
            ("back-key-node", "/v1/nodes", r#"{"node":"Rosa"}"#),
        ] {
            sqlx::query(
                "insert into idempotency_keys (tenant_id, actor, key, method, path, \
                 request_hash, expires_at, status_code, response_headers, response_body) \
                 values ($1, $2, $3, 'POST', $4, '\\x00', now() + interval '1 day', 200, '[]', $5)",
            )
            .bind(u.home_tenant_id)
            .bind(u.id)
            .bind(key)
            .bind(path)
            .bind(body.as_bytes())
            .execute(&mut *conn)
            .await
            .unwrap();
        }
        for sql in [
            "alter table idempotency_keys enable trigger idempotency_keys_answer",
            step,
        ] {
            sqlx::query(sql).execute(&mut *conn).await.unwrap();
        }
        let rows: Vec<(String, i16, Vec<u8>)> = sqlx::query_as(
            "select key, status_code, response_body from idempotency_keys order by key",
        )
        .fetch_all(&mut *conn)
        .await
        .unwrap();
        let got: Vec<(&str, i16, bool)> = rows
            .iter()
            .map(|(k, s, b)| (k.as_str(), *s, String::from_utf8_lossy(b).contains("Rosa")))
            .collect();
        assert_eq!(
            got,
            [
                ("back-key-code", 409, false),
                ("back-key-node", 200, true),
                ("back-key-rows", 409, false),
            ]
        );
    }

    /// The row of a `createShareLink` answer holds no `ruum_link_` token, and neither does the
    /// row of a `no-store` answer (`resolveShareLink`, whose access token has no prefix).
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_store_keeps_no_share_link_token(pool: sqlx::PgPool) {
        let a = super::postgres(pool.clone());
        let u = super::user(&a, "idem-link").await;
        let store = super::super::postgres::PgIdempotencyStore::new(pool.clone());
        let token = crate::sharing::rules::new_link_token();
        let answers = [
            (
                "create-link-0001",
                format!(r#"{{"share_link":{{"token":"{token}","url":"https://x/s#{token}"}}}}"#),
                vec![("content-type".to_string(), "application/json".to_string())],
            ),
            (
                "resolve-link-001",
                r#"{"access_token":"eyJhbGciOiJFZERTQSJ9.e30.c2ln"}"#.to_string(),
                vec![("cache-control".to_string(), "no-store".to_string())],
            ),
        ];
        for (key, body, headers) in answers {
            let k = KeyRef {
                tenant: u.home_tenant_id,
                actor: u.id.0,
                key: key.into(),
            };
            let h = request_hash("POST", "/v1/x", None, key.as_bytes());
            assert_eq!(
                store.begin(&k, "POST", "/v1/x", h).await.unwrap(),
                Begin::Fresh
            );
            store
                .finish(
                    &k,
                    &StoredResponse {
                        status: 201,
                        headers,
                        body: body.into_bytes(),
                    },
                )
                .await
                .unwrap();
            let Begin::Replay(r) = store.begin(&k, "POST", "/v1/x", h).await.unwrap() else {
                panic!("expected a replay");
            };
            assert_eq!(r.status, 409);
        }
        let mut conn = pool.acquire().await.unwrap();
        sqlx::query("select set_config('ruum.system', 'on', false)")
            .execute(&mut *conn)
            .await
            .unwrap();
        let bodies: Vec<Vec<u8>> = sqlx::query_scalar("select response_body from idempotency_keys")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
        assert_eq!(bodies.len(), 2);
        for b in bodies {
            let b = String::from_utf8_lossy(&b);
            assert!(
                !b.contains("ruum_link_") && !b.contains("access_token"),
                "{b}"
            );
        }
    }
}

/// The actions of the audit entries of `tenant`, oldest first.
pub(crate) async fn audit_actions(a: &Area, tenant: TenantId) -> Vec<crate::audit::AuditEntry> {
    let ctx = ctx(tenant, UserId::new());
    let mut items = a
        .audit
        .list(&ctx, crate::audit::AuditQuery::default())
        .await
        .unwrap()
        .items;
    items.reverse();
    items
}
