//! Card LIMITS-3 (backlog T-319): a copy of an app or a database, alone or inside a folder
//! copy, counts against the plan as a create does, on both node stores. The copy takes the
//! limit lock of the tenant before its transaction and keeps it until it has committed; the
//! app count includes copies whose app row the `copied` hook has not written yet. Each test
//! runs on the in-memory services and on the Postgres stores (nodes, typed nodes, tenants,
//! apps, databases; the in-memory engines).

use crate::actor::{Actor, Context};
use crate::apps::CreateApp;
use crate::databases::CreateDatabase;
use crate::error::{Error, ErrorCode};
use crate::identity::VerifiedLogin;
use crate::ids::{NodeId, TenantId};
use crate::nodes::{CopyRequest, NewNode, NodeKind, OnConflict};
use crate::tenants::Plan;
use crate::{Services, UserId};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

fn login(name: &str) -> VerifiedLogin {
    let run = uuid::Uuid::now_v7().simple().to_string();
    VerifiedLogin {
        issuer: "https://test.ruum.localhost".into(),
        subject: format!("{name}-{run}"),
        email: Some(format!("{name}-{run}@example.test")),
        email_verified: true,
        name: Some(name.into()),
        id_token: None,
    }
}

/// A person with a personal space (plan `free`: 3 apps, 1 SQLite database).
struct Space {
    tenant: TenantId,
    user: UserId,
    root: NodeId,
}

impl Space {
    async fn new(s: &Services, name: &str) -> Space {
        let user = s.identity.upsert_from_login(&login(name)).await.unwrap();
        let c = Context {
            tenant: user.home_tenant_id,
            actor: Actor::user(user.id),
            scope: None,
            idempotency_key: None,
        };
        let root = s.nodes.root(&c).await.unwrap().id;
        Space {
            tenant: user.home_tenant_id,
            user: user.id,
            root,
        }
    }

    fn ctx(&self) -> Context {
        Context {
            tenant: self.tenant,
            actor: Actor::user(self.user),
            scope: None,
            idempotency_key: None,
        }
    }

    async fn folder(&self, s: &Services, parent: NodeId, name: &str) -> NodeId {
        s.nodes
            .create(
                &self.ctx(),
                NewNode {
                    parent_id: parent,
                    name: name.into(),
                    kind: NodeKind::Folder,
                    node_type: None,
                    link: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .id
    }

    async fn app(&self, s: &Services, parent: NodeId, name: &str) -> NodeId {
        s.apps
            .create(
                &self.ctx(),
                CreateApp {
                    reuse_retired_address: false,
                    parent_id: parent,
                    name: name.into(),
                    settings: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id
    }

    async fn database(&self, s: &Services, parent: NodeId, name: &str) -> NodeId {
        s.databases
            .create(
                &self.ctx(),
                CreateDatabase {
                    parent_id: parent,
                    name: name.into(),
                    manifest: json!({ "engine": "sqlite", "version": "3", "plan": "shared-small" }),
                    source: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id
    }

    async fn copy(&self, s: &Services, node: NodeId, name: &str) -> crate::error::Result<NodeId> {
        copy_as(s, &self.ctx(), node, self.root, name).await
    }

    /// The plan of the space, written as the plan change writes it (under the limit lock).
    async fn set_plan(&self, s: &Services, plan: Plan) {
        let hold = s.tenants.hold_limits(self.tenant).await.unwrap();
        s.tenants
            .set_plan_audited(&self.ctx(), hold, plan, None, plan_entry(self.tenant))
            .await
            .unwrap();
    }

    /// The live typed nodes of a type: what the copies made.
    async fn typed(&self, s: &Services, type_name: &str) -> u32 {
        s.typed_nodes
            .count_live(self.tenant, type_name)
            .await
            .unwrap()
    }

    async fn sqlite(&self, s: &Services) -> u32 {
        s.databases.usage(self.tenant).await.unwrap().sqlite.count
    }
}

fn plan_entry(tenant: TenantId) -> crate::audit::NewAuditEntry {
    crate::audit::NewAuditEntry::new(crate::admin::plan::PLAN_CHANGED)
        .target("tenant", tenant)
        .data(json!({}))
}

async fn copy_as(
    s: &Services,
    c: &Context,
    node: NodeId,
    parent: NodeId,
    name: &str,
) -> crate::error::Result<NodeId> {
    s.nodes
        .copy(
            c,
            node,
            CopyRequest {
                parent_id: parent,
                name: Some(name.into()),
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .map(|w| w.value.id)
}

fn assert_plan_limit(r: crate::error::Result<NodeId>, what: &str) {
    match r {
        Err(e @ Error::Api(_)) => {
            assert_eq!(e.http_status(), 403, "{what}: {e:?}");
            assert_eq!(
                e.to_api().code,
                ErrorCode::PlanLimitReached,
                "{what}: {e:?}"
            );
        }
        other => panic!("{what}: expected plan_limit_reached, got {other:?}"),
    }
}

/// T-319: a copy of an app over the plan's app count is refused and makes nothing; an app
/// copy counts before its app row exists (no delivery has run here), so a create after it is
/// refused at the limit; the copy of the one Free SQLite database is refused; a folder copy
/// counts all its copies together (two apps where one fits) and is refused as a whole, also
/// when only its database is over. Positive controls: a copy within the limit, and a folder
/// copy without typed nodes, pass.
async fn copies_count_against_the_plan(s: Services) {
    // App copies, and a pending copy counted by the next create.
    let one = Space::new(&s, "copier").await;
    let a1 = one.app(&s, one.root, "First").await;
    one.app(&s, one.root, "Second").await;
    let copy = one.copy(&s, a1, "First copy").await;
    assert!(copy.is_ok(), "the third app fits Free: {copy:?}");
    assert_eq!(
        s.apps.store().count_apps(one.tenant).await.unwrap(),
        2,
        "no delivery ran: the copy has no app row yet"
    );
    assert_eq!(s.apps.plan_count(one.tenant).await.unwrap(), 3);
    let fourth = s
        .apps
        .create(
            &one.ctx(),
            CreateApp {
                reuse_retired_address: false,
                parent_id: one.root,
                name: "Fourth".into(),
                settings: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .map(|w| w.value.node.id);
    assert_plan_limit(fourth, "a create after a pending copy at the limit");
    assert_plan_limit(
        one.copy(&s, a1, "First copy 2").await,
        "a copy over the app count",
    );
    assert_eq!(
        one.typed(&s, crate::apps::NODE_TYPE).await,
        3,
        "no app was made"
    );

    // The one Free SQLite database.
    let db = one.database(&s, one.root, "Plants").await;
    assert_plan_limit(
        one.copy(&s, db, "Plants copy").await,
        "a copy over the database count",
    );
    assert_eq!(one.sqlite(&s).await, 1, "no database was made");

    // A folder copy in aggregate: two apps where one more fits.
    let two = Space::new(&s, "folders").await;
    let projects = two.folder(&s, two.root, "Projects").await;
    two.app(&s, projects, "Planner").await;
    two.app(&s, projects, "Tracker").await;
    assert_plan_limit(
        two.copy(&s, projects, "Projects copy").await,
        "a folder copy with two apps where one fits",
    );
    assert_eq!(two.typed(&s, crate::apps::NODE_TYPE).await, 2);
    let names: Vec<String> = s
        .nodes
        .list_children(&two.ctx(), two.root, Default::default(), Default::default())
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|n| n.name)
        .collect();
    assert!(
        !names.iter().any(|n| n == "Projects copy"),
        "the refused folder copy made a folder: {names:?}"
    );
    // A folder whose app fits but whose database does not: refused as a whole.
    let three = Space::new(&s, "mixed").await;
    let data = three.folder(&s, three.root, "Data").await;
    three.app(&s, data, "Viewer").await;
    three.database(&s, data, "Readings").await;
    assert_plan_limit(
        three.copy(&s, data, "Data copy").await,
        "a folder copy whose database is over the count",
    );
    assert_eq!(three.typed(&s, crate::apps::NODE_TYPE).await, 1);
    assert_eq!(three.sqlite(&s).await, 1);
    // Positive controls: a folder without typed nodes copies, and so does the same folder
    // on a plan with room.
    let empty = three.folder(&s, three.root, "Notes").await;
    assert!(three.copy(&s, empty, "Notes copy").await.is_ok());
    three.set_plan(&s, Plan::Personal).await;
    let copied = three.copy(&s, data, "Data copy").await;
    assert!(copied.is_ok(), "Personal has room: {copied:?}");
    assert_eq!(three.typed(&s, crate::apps::NODE_TYPE).await, 2);
    assert_eq!(three.sqlite(&s).await, 2);
}

/// T-319: a copy waits while the limit lock of its space is held (by a plan change), and then
/// counts against the plan written under that lock: a downgrade to Free that runs while the
/// copy waits makes the copy refuse. And a copy that committed first counts in the plan
/// change's app count (`AppService::plan_count`, which `admin::set_plan` reads), so the
/// downgrade sees it.
async fn a_copy_and_a_downgrade_are_serialized(s: Services) {
    let space = Space::new(&s, "racer").await;
    space.set_plan(&s, Plan::Personal).await;
    let a1 = space.app(&s, space.root, "One").await;
    space.app(&s, space.root, "Two").await;
    space.app(&s, space.root, "Three").await;
    // The plan change holds the lock; the copy waits for it.
    let hold = s.tenants.hold_limits(space.tenant).await.unwrap();
    let (nodes, c, root) = (s.nodes.clone(), space.ctx(), space.root);
    let copy = tokio::spawn(async move {
        nodes
            .copy(
                &c,
                a1,
                CopyRequest {
                    parent_id: root,
                    name: Some("One copy".into()),
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .map(|w| w.value.id)
    });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!copy.is_finished(), "a copy waits for the limit lock");
    assert_eq!(space.typed(&s, crate::apps::NODE_TYPE).await, 3);
    // The downgrade writes Free under the lock (three apps: at the Free limit).
    s.tenants
        .set_plan_audited(
            &space.ctx(),
            hold,
            Plan::Free,
            None,
            plan_entry(space.tenant),
        )
        .await
        .unwrap();
    let copied = tokio::time::timeout(Duration::from_secs(25), copy)
        .await
        .expect("the copy goes on")
        .unwrap();
    assert_plan_limit(copied, "a copy that waited for a downgrade to Free");
    assert_eq!(space.typed(&s, crate::apps::NODE_TYPE).await, 3);
    assert_eq!(s.tenants.find(space.tenant).await.unwrap().plan, Plan::Free);

    // The other order: on Personal again, a copy commits first and counts at once.
    space.set_plan(&s, Plan::Personal).await;
    assert!(space.copy(&s, a1, "One copy").await.is_ok());
    assert_eq!(
        s.apps.plan_count(space.tenant).await.unwrap(),
        4,
        "the plan change counts the copy before its app row exists"
    );
}

/// Review of LIMITS-3, required change 2: a folder copy with an app and a file with content
/// goes through on both stores. The in-memory node store drops the limit lock before it copies
/// the content (`MemoryContentStore::copy_head` takes no lock today: the storage recheck
/// belongs to uploads and `putContent`); the Postgres node store copies the content in the
/// copy's own transaction, under the lock (`blobs::postgres::copy_head` takes no lock either).
/// Expect the copy, the file's content in it, and one more app.
async fn a_folder_copy_with_content_and_an_app(s: Services) {
    let space = Space::new(&s, "content").await;
    let site = space.folder(&s, space.root, "Site").await;
    space.app(&s, site, "Shop").await;
    let notes = s
        .nodes
        .create(
            &space.ctx(),
            NewNode {
                parent_id: site,
                name: "notes.txt".into(),
                kind: NodeKind::File,
                node_type: None,
                link: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .id;
    s.transfers
        .put_content(
            &space.ctx(),
            notes,
            bytes::Bytes::from_static(b"water the lilies"),
            Some("text/plain".into()),
            None,
        )
        .await
        .unwrap();
    let before = s.apps.plan_count(space.tenant).await.unwrap();
    let copied = tokio::time::timeout(Duration::from_secs(25), space.copy(&s, site, "Site copy"))
        .await
        .expect("the copy does not wait for its own limit lock")
        .expect("a folder copy with an app and a file fits Free");
    assert_eq!(s.apps.plan_count(space.tenant).await.unwrap(), before + 1);
    let children = s
        .nodes
        .list_children(&space.ctx(), copied, Default::default(), Default::default())
        .await
        .unwrap()
        .items;
    let file = children
        .iter()
        .find(|n| n.name == "notes.txt")
        .expect("the file is in the copy");
    assert!(file.head_version.is_some(), "the copied file has a head");
    let c = s
        .transfers
        .open_content(&space.ctx(), file.id, None, None)
        .await
        .unwrap();
    let mut out = Vec::new();
    let mut body = c.body;
    while let Some(p) = futures::StreamExt::next(&mut body).await {
        out.extend_from_slice(&p.unwrap());
    }
    assert_eq!(out, b"water the lilies");
    assert!(
        children.iter().any(|n| n.name == "Shop"),
        "the app is in the copy: {children:?}"
    );
}

/// The Postgres stores of nodes, typed nodes, journal, identity and tenants, apps and
/// databases over `pool` (the in-memory engines and authz), wired as `ruum-server` wires them:
/// the database area builds the provider registry and gives the node store its hooks, then the
/// apps area registers its provider.
pub(crate) fn pg_services(pool: sqlx::PgPool) -> Services {
    pg_services_over(pool, Arc::new(crate::authz::memory::MemoryAuthz::default()))
}

/// [`pg_services`] over another authz engine.
pub(crate) fn pg_services_over(
    pool: sqlx::PgPool,
    authz: Arc<dyn crate::authz::Authz>,
) -> Services {
    pg_services_with(pool, authz, None)
}

/// [`pg_services`] whose node store takes `hooks` (they must hand on to the registry's hooks
/// of the services, [`HooksAfter`]).
fn pg_services_with(
    pool: sqlx::PgPool,
    authz: Arc<dyn crate::authz::Authz>,
    hooks: Option<Arc<HooksAfter>>,
) -> Services {
    use crate::databases::{self, DatabaseParts, PgDatabaseStore};
    use crate::privacy::keys::{PgTenantKeyStore, TenantKeys};
    let mut s = Services::in_memory();
    s.authz = authz.clone();
    s.freshness = Arc::new(crate::authz::outbox::PgFreshness::new(pool.clone()));
    s.journal = Arc::new(crate::journal::postgres::PgJournal::new(pool.clone()));
    let nodes = Arc::new(crate::nodes::postgres::PgNodeStore::new(
        pool.clone(),
        authz,
    ));
    if let Some(h) = &hooks {
        crate::nodes::NodeStore::set_typed_hooks(&*nodes, h.clone());
    }
    s.nodes = nodes;
    // The Postgres content store, as `blobs::setup::install_postgres` wires it: the Postgres
    // node store copies file content in its own transaction (`blobs::postgres::copy_head`).
    let blobs: Arc<dyn crate::blobs::BlobStore> =
        Arc::new(crate::blobs::memory::MemoryBlobStore::default());
    let content = Arc::new(crate::blobs::postgres::PgContentStore::new(
        pool.clone(),
        s.authz.clone(),
        s.nodes.clone(),
        blobs.clone(),
        crate::blobs::ContentSigner::random(),
    ));
    s.blobs = blobs;
    s.transfers = content.clone();
    s.versions = content;
    let typed = Arc::new(crate::providers::postgres::PgTypedNodeStore::new(
        pool.clone(),
    ));
    s.typed_nodes = typed.clone();
    let settings = crate::identity::setup::IdentitySettings::default();
    crate::identity::setup::install(&mut s, &settings, Some(pool.clone())).unwrap();
    let parts = DatabaseParts {
        engines: s.database_engines.clone(),
        keys: Arc::new(TenantKeys::new(
            Arc::new(PgTenantKeyStore::new(pool.clone())),
            databases::throwaway_kek(),
        )),
        store: Arc::new(PgDatabaseStore::new(pool.clone())),
        typed,
        columns: Arc::new(databases::classes::postgres::PgColumnStore::new(
            pool.clone(),
        )),
        masking: Arc::new(crate::privacy::RecordingMaskingRules::new()),
        grants: Arc::new(databases::access::grants::PgGrantStore::new(pool.clone())),
        queries: Arc::new(databases::query::PgQueryLog::new(pool.clone())),
    };
    databases::install(&mut s, parts).unwrap();
    crate::apps::install(&mut s, crate::apps::AppParts::postgres(pool)).unwrap();
    if let Some(h) = hooks {
        let inner =
            crate::providers::hooks::RegistryHooks::new(s.providers.clone(), s.tenants.clone());
        assert!(h.inner.set(Arc::new(inner)).is_ok());
    }
    s
}

/// The registry's hooks, and after the plan count of a copy the end of its limit lock: the
/// hold's session is ended, as Postgres ends a hold that sat idle for `LIMIT_HOLD_IDLE`.
struct HooksAfter {
    inner: std::sync::OnceLock<Arc<dyn crate::nodes::TypedHooks>>,
    pool: sqlx::PgPool,
}

impl HooksAfter {
    fn inner(&self) -> &dyn crate::nodes::TypedHooks {
        &**self.inner.get().expect("the registry's hooks")
    }

    /// Ends the session of the one hold of this test's database (the only connection idle in
    /// a transaction with a transaction ID: the row lock), and waits until it is gone.
    async fn end_the_hold(&self) {
        let ended: Vec<bool> = sqlx::query_scalar(
            "select pg_terminate_backend(pid) from pg_stat_activity \
             where datname = current_database() and pid <> pg_backend_pid() \
             and state = 'idle in transaction' and backend_xid is not null",
        )
        .fetch_all(&self.pool)
        .await
        .unwrap();
        assert_eq!(ended, vec![true], "one hold to end");
        for _ in 0..100 {
            let left: i64 = sqlx::query_scalar(
                "select count(*) from pg_stat_activity where datname = current_database() \
                 and pid <> pg_backend_pid() and backend_xid is not null",
            )
            .fetch_one(&self.pool)
            .await
            .unwrap();
            if left == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the hold did not end");
    }
}

#[async_trait::async_trait]
impl crate::nodes::TypedHooks for HooksAfter {
    fn provider_for(&self, type_name: &str, hook: crate::providers::HookKind) -> Option<String> {
        self.inner().provider_for(type_name, hook)
    }

    async fn check_new_typed(&self, ctx: &Context, type_name: &str) -> crate::error::Result<()> {
        self.inner().check_new_typed(ctx, type_name).await
    }

    async fn admit_copies(
        &self,
        ctx: &Context,
        sources: &[crate::nodes::Node],
    ) -> crate::error::Result<Option<crate::tenants::LimitHold>> {
        let hold = self.inner().admit_copies(ctx, sources).await?;
        assert!(hold.is_some(), "the copy of an app takes the limit lock");
        self.end_the_hold().await;
        Ok(hold)
    }

    async fn confirm_copies(
        &self,
        hold: &mut crate::tenants::LimitHold,
    ) -> crate::error::Result<()> {
        self.inner().confirm_copies(hold).await
    }
}

/// Kimi review of LIMITS-3, finding 1: Postgres ends a limit lock whose connection sat idle
/// for 60 s, so a long copy could commit after a plan change or a create counted without it.
/// The copy checks its hold just before it commits: here the hold ends right after the count,
/// and the copy is refused (`409`, retryable) and makes nothing. A copy with a live hold
/// passes (positive control).
async fn a_copy_whose_limit_lock_ended_does_not_commit(pool: sqlx::PgPool) {
    let hooks = Arc::new(HooksAfter {
        inner: std::sync::OnceLock::new(),
        pool: pool.clone(),
    });
    let s = pg_services_with(
        pool.clone(),
        Arc::new(crate::authz::memory::MemoryAuthz::default()),
        Some(hooks),
    );
    let space = Space::new(&s, "ended").await;
    let app = space.app(&s, space.root, "Lonely").await;
    match space.copy(&s, app, "Lonely copy").await {
        Err(e @ Error::Api(_)) => {
            assert_eq!(e.http_status(), 409, "{e:?}");
            assert_eq!(e.to_api().code, ErrorCode::Conflict, "{e:?}");
        }
        other => panic!("a copy without its limit lock: {other:?}"),
    }
    assert_eq!(
        space.typed(&s, crate::apps::NODE_TYPE).await,
        1,
        "nothing made"
    );
    let plain = pg_services(pool);
    let again = Space::new(&plain, "alive").await;
    let app = again.app(&plain, again.root, "Busy").await;
    assert!(again.copy(&plain, app, "Busy copy").await.is_ok());
}

/// The in-memory services, wired as `Services::in_memory` wires them.
fn memory_services() -> Services {
    Services::in_memory()
}

/// T-319: both counted types have an admission in the registry of the services (a type
/// without one would copy without a count).
#[test]
fn apps_and_databases_count_their_copies() {
    let s = memory_services();
    for t in [crate::apps::NODE_TYPE, crate::databases::NODE_TYPE] {
        let a = s.providers.copy_admission(t);
        assert!(
            a.is_some_and(|w| w.upgrade().is_some()),
            "no copy admission for {t}"
        );
    }
}

mod memory_impl {
    #[tokio::test]
    async fn copies_count_against_the_plan() {
        super::copies_count_against_the_plan(super::memory_services()).await;
    }

    #[tokio::test]
    async fn a_copy_and_a_downgrade_are_serialized() {
        super::a_copy_and_a_downgrade_are_serialized(super::memory_services()).await;
    }

    #[tokio::test]
    async fn a_folder_copy_with_content_and_an_app() {
        super::a_folder_copy_with_content_and_an_app(super::memory_services()).await;
    }
}

/// Card CORE-3, backlog T-336: a database whose first manifest version is not there yet cannot be
/// copied, alone or in a folder: `409` with a hint, not an internal error, and nothing is made.
async fn a_database_without_a_manifest_is_not_copied(pool: sqlx::PgPool) {
    let s = pg_services(pool.clone());
    let space = Space::new(&s, "early").await;
    let folder = space.folder(&s, space.root, "Work").await;
    let db = space.database(&s, folder, "Plants").await;
    let mut tx = crate::journal::postgres::begin_tenant(&pool, space.tenant)
        .await
        .unwrap();
    sqlx::query("update nodes set head_version = null where tenant_id = $1 and id = $2")
        .bind(space.tenant)
        .bind(db)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    for source in [db, folder] {
        let e = space.copy(&s, source, "Copy").await.unwrap_err().to_api();
        assert_eq!(e.code, ErrorCode::Conflict, "{e:?}");
        assert_eq!(e.hint.as_deref(), Some("database_not_ready"));
        assert!(!e.message.contains("Plants"), "{e:?}");
    }
    assert_eq!(space.typed(&s, crate::databases::NODE_TYPE).await, 1);
}

mod postgres_impl {
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_database_without_a_manifest_is_not_copied(
        _opts: sqlx::postgres::PgPoolOptions,
        connect: sqlx::postgres::PgConnectOptions,
    ) {
        crate::identity::tests::with_detached_test_pool(
            connect,
            super::a_database_without_a_manifest_is_not_copied,
        )
        .await;
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn a_copy_whose_limit_lock_ended_does_not_commit(
        _opts: sqlx::postgres::PgPoolOptions,
        connect: sqlx::postgres::PgConnectOptions,
    ) {
        crate::identity::tests::with_detached_test_pool(
            connect,
            super::a_copy_whose_limit_lock_ended_does_not_commit,
        )
        .await;
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn copies_count_against_the_plan(
        _opts: sqlx::postgres::PgPoolOptions,
        connect: sqlx::postgres::PgConnectOptions,
    ) {
        crate::identity::tests::with_detached_test_pool(connect, |pool| async move {
            super::copies_count_against_the_plan(super::pg_services(pool)).await
        })
        .await;
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn a_copy_and_a_downgrade_are_serialized(
        _opts: sqlx::postgres::PgPoolOptions,
        connect: sqlx::postgres::PgConnectOptions,
    ) {
        crate::identity::tests::with_detached_test_pool(connect, |pool| async move {
            super::a_copy_and_a_downgrade_are_serialized(super::pg_services(pool)).await
        })
        .await;
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn a_folder_copy_with_content_and_an_app(
        _opts: sqlx::postgres::PgPoolOptions,
        connect: sqlx::postgres::PgConnectOptions,
    ) {
        crate::identity::tests::with_detached_test_pool(connect, |pool| async move {
            super::a_folder_copy_with_content_and_an_app(super::pg_services(pool)).await
        })
        .await;
    }
}
