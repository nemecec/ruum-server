//! Card DBCOPY: the durable jobs on both stores, and the provider that runs them on the memory
//! engine. "A server" is a [`DatabaseProvider`] of its own over the same stores and engine.

use super::*;
use crate::databases::branches::CreateBranch;
use crate::databases::provider::{
    COPY_LEASE, CopyKillPoint, DatabaseProvider, MAX_CLEANUP_ATTEMPTS, MAX_COPY_ATTEMPTS,
    MESSAGE_BRANCH_FAILED, MESSAGE_BRANCH_TOO_LARGE, MESSAGE_COPY_FAILED, NO_JOB_GRACE,
    NoPlatformCalls, OrphanRound, OrphanSweep, Orphans, ProviderDeps, REASON_BRANCH_FAILED,
    REASON_COPY_FAILED, REASON_IN_TRASH,
};
use crate::databases::tests::{World, ctx, row, seed_pg_database, settled};
use crate::databases::{
    CreateDatabase, DatabaseParts, DatabaseSettings, DatabaseStore, Engines, NODE_TYPE,
    PROVIDER_ID, install,
};
use crate::nodes::{CopyRequest, NewTyped, OnConflict, RestoreRequest};
use crate::providers::deliveries::{Backoff, DeliveryWorker};
use crate::providers::reconciler::{ReconcileRound, Reconciler};
use crate::providers::store::{StoreReports, TypedNodeRow};
use crate::providers::{HookDelivery, HookKind, Provider, ProviderRegistry, ProviderState};
use ruum_dbengine::memory::MemoryEngine;
use ruum_dbengine::{
    CopyData, DatabaseEngine, DatabaseRef, EngineKind, MigrationRequest, NewDatabase, RoleKind,
    RoleRef, StatementMode, StatementRequest,
};
use serde_json::json;
use std::sync::Arc;

/// The memory services with an engine that the test holds, and a source database `src` with the
/// table `people (email text)` and one row.
struct T {
    w: World,
    engine: Arc<MemoryEngine>,
    a: crate::actor::Context,
    src: NodeId,
}

const MINUTE: Duration = Duration::from_secs(60);

impl T {
    async fn new() -> T {
        let mut w = crate::databases::tests::world().await;
        let engine = Arc::new(MemoryEngine::new());
        let shared: Arc<dyn DatabaseEngine> = engine.clone();
        let d = w.s.databases.deps().clone();
        let parts = DatabaseParts {
            engines: Engines {
                postgres: Some(shared.clone()),
                sqlite: Some(shared),
            },
            keys: w.s.tenant_keys.clone(),
            store: w.handles.databases.clone(),
            typed: w.handles.typed.clone(),
            columns: d.columns.clone(),
            masking: d.masking.clone(),
            grants: d.grants.clone(),
            queries: Arc::new(crate::databases::query::MemoryQueryLog::new()),
        };
        install(&mut w.s, parts).unwrap();
        let a = ctx(w.team.id, w.alice);
        let mut t = T {
            w,
            engine,
            a,
            src: NodeId::new(),
        };
        t.src = t.source("Source").await;
        t
    }

    fn tenant(&self) -> TenantId {
        self.w.team.id
    }

    fn store(&self) -> &MemoryDatabaseStore {
        &self.w.handles.databases
    }

    /// The server that the services use.
    fn server(&self) -> Arc<DatabaseProvider> {
        self.w.s.databases.deps().provider.clone()
    }

    fn deps(&self, max_branch_source_bytes: i64) -> ProviderDeps {
        let d = self.w.s.databases.deps();
        ProviderDeps {
            engines: d.engines.clone(),
            keys: self.w.s.tenant_keys.clone(),
            store: d.store.clone(),
            typed: d.typed.clone(),
            platform: Arc::new(StoreReports::new(
                d.typed.clone(),
                Arc::new(NoPlatformCalls),
            )),
            masking: d.masking.clone(),
            columns: d.columns.clone(),
            max_branch_source_bytes,
        }
    }

    /// Another server, or this one after a restart: it knows only the stores and the engine.
    fn other_server(&self) -> Arc<DatabaseProvider> {
        self.server_with_lease(COPY_LEASE)
    }

    fn server_with_lease(&self, lease: Duration) -> Arc<DatabaseProvider> {
        let max = DatabaseSettings::default().max_branch_source_bytes;
        Arc::new(DatabaseProvider::with_lease(self.deps(max), lease))
    }

    async fn source(&self, name: &str) -> NodeId {
        let manifest = json!({ "engine": "sqlite", "version": "3", "plan": "shared-small" });
        let id = self
            .w
            .s
            .databases
            .create(
                &self.a,
                CreateDatabase {
                    parent_id: self.w.folder,
                    name: name.into(),
                    manifest: manifest.clone(),
                    source: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
        assert_eq!(
            settled(&self.w.s, &self.a, id).await.status.state,
            ProviderState::Ready
        );
        let key = self
            .w
            .s
            .tenant_keys
            .engine_key(self.tenant(), None)
            .await
            .unwrap();
        self.engine
            .apply_migration(
                &self.made(id).await.unwrap().database_ref(),
                &key,
                &MigrationRequest {
                    up: "CREATE TABLE people (email text); \
                         INSERT INTO people VALUES ('alice@example.com');"
                        .into(),
                    timeout: Duration::from_secs(30),
                    dry_run: false,
                },
                &crate::databases::query::interim_catalog_sync(EngineKind::Sqlite, &manifest),
            )
            .await
            .unwrap();
        id
    }

    async fn deliver(&self) {
        DeliveryWorker::new(
            self.w.s.typed_nodes.clone(),
            self.w.s.providers.clone(),
            Backoff::default(),
        )
        .run_once(100)
        .await
        .unwrap();
    }

    /// A new copy of the source; its `copied` hook is not delivered yet.
    async fn copy(&self) -> NodeId {
        self.w
            .s
            .nodes
            .copy(
                &self.a,
                self.src,
                CopyRequest {
                    parent_id: self.w.folder,
                    name: None,
                    on_conflict: OnConflict::Rename,
                },
            )
            .await
            .unwrap()
            .value
            .id
    }

    async fn branch(&self, name: &str) -> NodeId {
        self.w
            .s
            .databases
            .create_branch(
                &self.a,
                self.src,
                CreateBranch {
                    name: name.into(),
                    data: DataCopy::Full,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id
    }

    /// Starts a copy or a branch on the first server and kills that server at `point`.
    async fn killed(&self, kind: CopyJobKind, point: CopyKillPoint) -> NodeId {
        let at = self.server().kill_next_copy_at(point);
        let node = self.start(kind).await;
        at.reached().await;
        node
    }

    async fn start(&self, kind: CopyJobKind) -> NodeId {
        match kind {
            CopyJobKind::Branch => self.branch(&format!("b{}", NodeId::new())).await,
            _ => {
                let node = self.copy().await;
                self.deliver().await;
                node
            }
        }
    }

    /// The lease or the wait of the job ends, and `server` takes over what it finds.
    async fn take_over(&self, server: &DatabaseProvider, node: NodeId) {
        self.store().expire_copy_lease(self.tenant(), node);
        assert_eq!(sweep(server).await, 1);
    }

    async fn reconcile(&self, server: &Arc<DatabaseProvider>) -> ReconcileRound {
        let mut reg = ProviderRegistry::new();
        reg.register(server.clone()).unwrap();
        Reconciler::new(self.w.s.typed_nodes.clone(), Arc::new(reg))
            .settled(Duration::ZERO)
            .run_once()
            .await
            .unwrap()
    }

    async fn job(&self, node: NodeId) -> CopyJob {
        self.store()
            .get_copy_job(self.tenant(), node)
            .await
            .unwrap()
            .expect("a job")
    }

    async fn made(&self, node: NodeId) -> Option<DatabaseRow> {
        self.store().get(self.tenant(), node).await.unwrap()
    }

    async fn typed(&self, node: NodeId) -> TypedNodeRow {
        self.w
            .s
            .typed_nodes
            .get(self.tenant(), node)
            .await
            .unwrap()
            .unwrap()
    }

    async fn state(&self, node: NodeId) -> ProviderState {
        self.typed(node).await.state
    }

    /// The engine databases that hold `node`, by name.
    async fn engine_names(&self, node: NodeId) -> Vec<String> {
        let all = self.engine.unknown_databases(&[]).await.unwrap();
        all.into_iter()
            .map(|u| u.database)
            .filter(|d| d.node_id == node.0)
            .map(|d| d.engine_name)
            .collect()
    }

    /// An engine database of `node` that no job and no row names.
    async fn stray(&self, node: NodeId) -> DatabaseRef {
        let src = self.made(self.src).await.unwrap().database_ref();
        let key = self
            .w
            .s
            .tenant_keys
            .engine_key(self.tenant(), None)
            .await
            .unwrap();
        self.engine
            .copy_database(
                &src,
                &key,
                &NewDatabase {
                    tenant_id: self.tenant().0,
                    node_id: node.0,
                    engine_version: "3".into(),
                    extensions: Vec::new(),
                    engine_name: None,
                },
                &CopyData::Full,
                &key,
            )
            .await
            .unwrap()
            .database
    }

    async fn emails(&self, node: NodeId) -> Vec<ruum_dbengine::Value> {
        let row = self.made(node).await.unwrap();
        let key = self
            .w
            .s
            .tenant_keys
            .engine_key(self.tenant(), row.key_node_id)
            .await
            .unwrap();
        let out = self
            .engine
            .execute(
                &RoleRef::new(row.database_ref(), RoleKind::SecretRead).unwrap(),
                &key,
                &StatementRequest {
                    sql: "SELECT email FROM people".into(),
                    params: vec![],
                    mode: StatementMode::Read,
                    timeout: Duration::from_secs(30),
                    max_rows: 10,
                    max_bytes: None,
                },
            )
            .await
            .unwrap();
        out.rows.into_iter().map(|mut r| r.remove(0)).collect()
    }

    /// `node` is ready, on exactly one engine database that holds the source's row.
    async fn assert_ready(&self, node: NodeId) {
        assert_eq!(self.state(node).await, ProviderState::Ready);
        let row = self.made(node).await.unwrap();
        assert_eq!(self.engine_names(node).await, [row.engine_name]);
        assert_eq!(
            self.emails(node).await,
            [ruum_dbengine::Value::Text("alice@example.com".into())]
        );
    }
}

/// One look of `server`; waits for the jobs that it took over.
async fn sweep(server: &DatabaseProvider) -> usize {
    let tasks = server.take_over_copy_jobs().await.unwrap();
    let n = tasks.len();
    for t in tasks {
        t.await.unwrap();
    }
    n
}

async fn until(what: &str, check: impl AsyncFn() -> bool) {
    for _ in 0..1000 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{what} did not happen");
}

// -------------------------------------------------------------------------------- kills

/// P-18 and DB-5: a server that dies at any step of a copy or a branch leaves a job that another
/// server ends. The half-made database is gone, and never the one that is handed out.
#[tokio::test]
async fn a_server_killed_at_any_step_leaves_a_database_that_gets_ready() {
    let t = T::new().await;
    for kind in [CopyJobKind::Copy, CopyJobKind::Branch] {
        for (point, named, made) in [
            (CopyKillPoint::BeforeEngine, 0, 0),
            (CopyKillPoint::AfterNameBeforeEngine, 1, 0),
            (CopyKillPoint::AfterEngineBeforeFinish, 1, 1),
        ] {
            let node = t.killed(kind, point).await;
            assert_eq!(t.state(node).await, ProviderState::Provisioning);
            assert!(t.made(node).await.is_none());
            // The name is written before the engine makes the database.
            let job = t.job(node).await;
            assert_eq!(job.engine_names.len(), named, "{kind:?} {point:?}");
            assert_eq!(t.engine_names(node).await.len(), made);
            // While the lease lives, nobody else works on it.
            let other = t.other_server();
            assert_eq!(sweep(&other).await, 0);
            t.take_over(&other, node).await;
            t.assert_ready(node).await;
            let row = t.made(node).await.unwrap();
            assert!(!job.engine_names.contains(&row.engine_name));
            assert_eq!(t.job(node).await.state, CopyJobState::Ready);
        }
    }
}

/// A server that dies after the commit, or after the job failed, but before its report: the
/// status of the next poll comes from the rows.
#[tokio::test]
async fn a_server_killed_before_its_report_loses_nothing() {
    let t = T::new().await;
    let node = t
        .killed(CopyJobKind::Copy, CopyKillPoint::AfterFinishBeforeReport)
        .await;
    assert_eq!(t.state(node).await, ProviderState::Provisioning);
    let other = t.other_server();
    assert_eq!(t.reconcile(&other).await.stored, 1);
    t.assert_ready(node).await;

    let doomed = t.source("Doomed").await;
    let t2 = T { src: doomed, ..t };
    let node = t2.copy().await;
    t2.store().delete(t2.tenant(), doomed).await.unwrap();
    let at = t2
        .server()
        .kill_next_copy_at(CopyKillPoint::AfterFailBeforeReport);
    t2.deliver().await;
    at.reached().await;
    assert_eq!(t2.state(node).await, ProviderState::Provisioning);
    assert_eq!(t2.reconcile(&other).await.stored, 1);
    let row = t2.typed(node).await;
    assert_eq!(row.state, ProviderState::Failed);
    assert_eq!(row.reason.as_deref(), Some(REASON_COPY_FAILED));
    assert_eq!(row.message.as_deref(), Some(MESSAGE_COPY_FAILED));
}

/// A job whose servers die again and again ends as failed, with no engine database.
#[tokio::test]
async fn a_job_that_kills_every_server_ends_as_failed() {
    let t = T::new().await;
    let node = t
        .killed(CopyJobKind::Copy, CopyKillPoint::AfterEngineBeforeFinish)
        .await;
    let other = t.other_server();
    for _ in 1..MAX_COPY_ATTEMPTS {
        other.kill_next_copy_at(CopyKillPoint::AfterEngineBeforeFinish);
        t.take_over(&other, node).await;
        assert_eq!(t.state(node).await, ProviderState::Provisioning);
        // Each try drops what the one before it made.
        assert_eq!(t.engine_names(node).await.len(), 1);
    }
    t.take_over(&other, node).await;
    let row = t.typed(node).await;
    assert_eq!(row.state, ProviderState::Failed);
    assert_eq!(row.message.as_deref(), Some(MESSAGE_COPY_FAILED));
    assert!(t.engine_names(node).await.is_empty());
}

/// An engine error that may go away: three tries with a wait before each, then `failed` with a
/// text that says what to do. Every half-made database is gone.
#[tokio::test]
async fn a_failing_copy_is_tried_three_times_with_waits() {
    let t = T::new().await;
    t.engine.fail_next_copy(3);
    let node = t.start(CopyJobKind::Copy).await;
    let other = t.other_server();
    for attempt in 1..MAX_COPY_ATTEMPTS {
        until("the end of the try", async || {
            t.job(node).await.claim_token.is_none()
        })
        .await;
        let job = t.job(node).await;
        assert_eq!((job.attempts, job.state), (attempt, CopyJobState::Running));
        assert!(t.engine_names(node).await.is_empty());
        assert_eq!(t.state(node).await, ProviderState::Provisioning);
        // It waits: nobody takes it now.
        let wait = [30, 120][usize::try_from(attempt - 1).unwrap()];
        let left = t.store().copy_wait(t.tenant(), node);
        assert!(left > Duration::from_secs(wait - 5) && left <= Duration::from_secs(wait));
        assert!(job.lease_live);
        assert_eq!(sweep(&other).await, 0);
        t.take_over(&other, node).await;
    }
    let row = t.typed(node).await;
    assert_eq!(row.state, ProviderState::Failed);
    assert_eq!(row.message.as_deref(), Some(MESSAGE_COPY_FAILED));
    assert!(MESSAGE_COPY_FAILED.contains("Copy the database again"));
    assert!(t.engine_names(node).await.is_empty());
    // The source was opened again before the second and the third try and before the end.
    assert_eq!(t.engine.reopened(), 3);

    // One failure alone does not end a copy.
    t.engine.fail_next_copy(1);
    let node = t.start(CopyJobKind::Copy).await;
    until("the end of the try", async || {
        t.job(node).await.claim_token.is_none()
    })
    .await;
    t.take_over(&other, node).await;
    t.assert_ready(node).await;
}

// ------------------------------------------------------------------------ several servers

/// DB-8: while one server makes a branch, another one neither sends the create again, nor fails
/// it, nor makes a second one.
#[tokio::test]
async fn two_servers_make_one_branch() {
    let t = T::new().await;
    let at = t
        .server()
        .pause_next_copy_at(CopyKillPoint::AfterEngineBeforeFinish);
    let node = t.start(CopyJobKind::Branch).await;
    at.reached().await;
    let other = t.other_server();
    let round = t.reconcile(&other).await;
    assert_eq!((round.created, round.failed, round.errors), (0, 0, 0));
    assert_eq!(t.state(node).await, ProviderState::Provisioning);
    let typed = t.typed(node).await;
    let again = other
        .create_typed_node(
            DeliveryId::new(),
            crate::providers::CreateTypedNodeRequest {
                tenant_id: t.tenant(),
                node_id: node,
                parent_id: Some(t.src),
                type_name: NODE_TYPE.into(),
                version_id: typed.desired_version,
                manifest: t
                    .store()
                    .manifest(t.tenant(), typed.desired_version)
                    .await
                    .unwrap()
                    .unwrap(),
                source: crate::providers::Source::Branch {
                    node_id: t.src,
                    data: DataCopy::Full,
                },
                by: t.a.actor.into(),
            },
        )
        .await
        .unwrap();
    assert!(!again.is_done());
    assert_eq!(sweep(&other).await, 0);
    assert_eq!(t.engine_names(node).await.len(), 1);
    at.go_on();
    until("the branch", async || {
        t.state(node).await == ProviderState::Ready
    })
    .await;
    t.assert_ready(node).await;
    assert_eq!(t.job(node).await.attempts, 1);
}

/// A server stands still around the engine's work for longer than its lease, and its lock on the
/// source is gone (while it has the lock, the next holder waits). The
/// next holder drops the half-made database and makes its own; the first one then commits
/// nothing, reports nothing and drops only its own.
#[tokio::test]
async fn a_late_server_changes_nothing_of_the_next_holder() {
    let t = T::new().await;
    for point in [
        CopyKillPoint::AfterNameBeforeEngine,
        CopyKillPoint::AfterEngineBeforeFinish,
    ] {
        let at = t.server().pause_next_copy_at(point);
        let node = t.start(CopyJobKind::Copy).await;
        at.reached().await;
        let first = t.job(node).await.engine_names;
        t.store().lose_migration_lock(t.tenant(), t.src);
        t.take_over(&t.other_server(), node).await;
        t.assert_ready(node).await;
        let (made, reported) = (t.made(node).await.unwrap(), t.typed(node).await);
        // A try never uses the name of another one, so a late drop cannot meet the new database.
        assert!(!first.contains(&made.engine_name));
        at.go_on();
        // The late server drops its own database, if it still made one.
        tokio::time::sleep(Duration::from_millis(300)).await;
        until("the late server's end", async || {
            t.engine_names(node).await.len() == 1
        })
        .await;
        t.assert_ready(node).await;
        assert_eq!(t.made(node).await.unwrap().engine_name, made.engine_name);
        assert_eq!(t.typed(node).await.generation, reported.generation);
    }
}

/// A copy that takes longer than its lease renews it, so nobody takes it over.
#[tokio::test]
async fn a_long_copy_keeps_its_lease() {
    let t = T::new().await;
    let server = t.server_with_lease(Duration::from_millis(600));
    let node = t
        .killed(CopyJobKind::Copy, CopyKillPoint::BeforeEngine)
        .await;
    // The copy waits for the source's lock: a migration of the source runs.
    let lock = t
        .store()
        .lock_migrations(t.tenant(), t.src, MINUTE)
        .await
        .unwrap();
    t.store().expire_copy_lease(t.tenant(), node);
    let tasks = server.take_over_copy_jobs().await.unwrap();
    assert_eq!(tasks.len(), 1);
    tokio::time::sleep(Duration::from_millis(2000)).await;
    assert_eq!(sweep(&t.other_server()).await, 0);
    assert_eq!(t.job(node).await.attempts, 2);
    lock.release().await;
    for task in tasks {
        task.await.unwrap();
    }
    t.assert_ready(node).await;
}

/// A server that lost its lease before the engine's work makes nothing.
#[tokio::test]
async fn a_server_without_a_lease_asks_the_engine_for_nothing() {
    let t = T::new().await;
    let lock = t
        .store()
        .lock_migrations(t.tenant(), t.src, MINUTE)
        .await
        .unwrap();
    let node = t.start(CopyJobKind::Copy).await;
    until("the job", async || {
        t.store()
            .get_copy_job(t.tenant(), node)
            .await
            .unwrap()
            .is_some()
    })
    .await;
    t.store().expire_copy_lease(t.tenant(), node);
    lock.release().await;
    until("the late server's end", async || {
        t.store().migration_lock_free(t.tenant(), t.src).await
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(t.job(node).await.engine_names.is_empty());
    assert!(t.engine_names(node).await.is_empty());
    assert_eq!(t.state(node).await, ProviderState::Provisioning);
}

// ------------------------------------------------------------------------- mixed releases

/// A server of the release before this card makes a copy or a branch without a job: this release
/// waits for it, drops nothing, and calls it lost only after a long time.
#[tokio::test]
async fn a_copy_of_the_previous_release_is_not_lost_and_not_dropped() {
    let t = T::new().await;
    let copy = t.copy().await;
    let at = t.server().kill_next_copy_at(CopyKillPoint::BeforeEngine);
    let branch = t.branch("old").await;
    at.reached().await;
    let token = t.job(branch).await.claim_token;
    assert!(
        t.store()
            .delete_copy_job(t.tenant(), branch, token)
            .await
            .unwrap()
    );
    let mut strays = Vec::new();
    for node in [copy, branch] {
        strays.push(t.stray(node).await);
    }
    let other = t.other_server();
    let round = t.reconcile(&other).await;
    assert_eq!((round.created, round.failed, round.errors), (0, 0, 0));
    assert_eq!(sweep(&other).await, 0);
    for (node, db) in [copy, branch].into_iter().zip(&strays) {
        assert_eq!(t.state(node).await, ProviderState::Provisioning);
        assert_eq!(
            t.engine_names(node).await,
            std::slice::from_ref(&db.engine_name)
        );
    }
    // The old server ends the copy: the rows say so to everybody.
    let made = DatabaseRow {
        engine_name: strays[0].engine_name.clone(),
        ..row(t.tenant(), copy, EngineKind::Sqlite)
    };
    t.store().insert(&made, &[]).await.unwrap();
    t.reconcile(&other).await;
    t.assert_ready(copy).await;
    // The branch never ends: after the grace it fails with a text that says what to do.
    t.w.handles
        .typed
        .age(t.tenant(), branch, NO_JOB_GRACE + MINUTE);
    assert_eq!(t.reconcile(&other).await.failed, 1);
    let typed = t.typed(branch).await;
    assert_eq!(typed.state, ProviderState::Failed);
    assert_eq!(typed.message.as_deref(), Some(MESSAGE_BRANCH_FAILED));

    // A copy whose hook never came (P-18, stuck since an old release).
    let lost = t.copy().await;
    let server = t.other_server();
    assert_eq!(t.reconcile(&server).await.stored, 0);
    t.w.handles
        .typed
        .age(t.tenant(), lost, NO_JOB_GRACE + MINUTE);
    t.reconcile(&server).await;
    let typed = t.typed(lost).await;
    assert_eq!(typed.state, ProviderState::Failed);
    assert_eq!(typed.message.as_deref(), Some(MESSAGE_COPY_FAILED));
}

/// After a rollback a server of the previous release makes the database of a node whose job a
/// newer server left, or both make it at the same time: the row wins, and the job drops only
/// what it named.
#[tokio::test]
async fn a_database_of_the_previous_release_ends_the_job() {
    let t = T::new().await;
    // The job is left behind, then the old release makes the database.
    let left = t
        .killed(CopyJobKind::Copy, CopyKillPoint::AfterEngineBeforeFinish)
        .await;
    // The job runs while the old release makes the database.
    let at = t
        .server()
        .pause_next_copy_at(CopyKillPoint::AfterEngineBeforeFinish);
    let both = t.start(CopyJobKind::Copy).await;
    at.reached().await;
    for node in [left, both] {
        assert_eq!(t.engine_names(node).await.len(), 1);
        let db = t.stray(node).await;
        let made = DatabaseRow {
            engine_name: db.engine_name,
            ..row(t.tenant(), node, EngineKind::Sqlite)
        };
        t.store().insert(&made, &[]).await.unwrap();
    }
    at.go_on();
    until("the end of the job", async || {
        t.job(both).await.state == CopyJobState::Ready
    })
    .await;
    let other = t.other_server();
    t.take_over(&other, left).await;
    assert_eq!(t.job(left).await.state, CopyJobState::Ready);
    t.reconcile(&other).await;
    t.assert_ready(left).await;
    t.assert_ready(both).await;
}

// ------------------------------------------------------------------------- what is dropped

/// The clean-up of a job drops the names that the job wrote, and nothing else of the same
/// tenant and node: a database that a restore or another server made has the same tenant and
/// node. Nor does it drop a database that the engine marked as handed out: after the platform's
/// database went back to an earlier time, an old job can name the live database of its node.
#[tokio::test]
async fn a_job_drops_only_what_it_named() {
    let t = T::new().await;
    let node = t
        .killed(CopyJobKind::Copy, CopyKillPoint::AfterEngineBeforeFinish)
        .await;
    let half = t.job(node).await.engine_names.remove(0);
    let stray = t.stray(node).await.engine_name;
    t.take_over(&t.other_server(), node).await;
    let mut left = vec![t.made(node).await.unwrap().engine_name, stray];
    left.sort();
    assert_eq!(t.engine_names(node).await, left);
    assert!(!left.contains(&half));

    let node = t
        .killed(CopyJobKind::Copy, CopyKillPoint::AfterEngineBeforeFinish)
        .await;
    let live = DatabaseRef {
        tenant_id: t.tenant().0,
        node_id: node.0,
        cluster: "memory".into(),
        engine_name: t.job(node).await.engine_names.remove(0),
    };
    t.engine.mark_in_use(&live).await.unwrap();
    t.take_over(&t.other_server(), node).await;
    assert!(t.engine_names(node).await.contains(&live.engine_name));

    // Every database that a job hands out gets the mark.
    let node = t.start(CopyJobKind::Copy).await;
    until("the copy", async || {
        t.state(node).await == ProviderState::Ready
    })
    .await;
    let db = t.made(node).await.unwrap().database_ref();
    assert!(!t.engine.drop_unfinished(&db, true).await.unwrap());
}

/// T-192: no copy of personal data outlives its node. While a job runs, the `purged` hook is
/// refused with `503` (the platform sends it again), because only the job knows the name of the
/// database that a server may be making right now. The holder, or the server that takes the job
/// over, drops the database and ends the job; then the hook ends.
#[tokio::test]
async fn a_purge_waits_for_the_job_and_leaves_no_copy() {
    let t = T::new().await;
    let purge = async |node| {
        t.w.s.nodes.trash(&t.a, node, None).await.unwrap();
        t.w.s.nodes.purge(&t.a, node).await.unwrap();
    };
    let hook = async |node| {
        t.other_server()
            .deliver_hook(
                DeliveryId::new(),
                HookDelivery {
                    hook: HookKind::Purged,
                    tenant_id: t.tenant(),
                    node_id: Some(node),
                    seq: Some(9),
                    target_node_id: None,
                    data: None,
                    by: t.a.actor.into(),
                    at: crate::now(),
                },
            )
            .await
    };
    let gone = async |node| {
        assert!(hook(node).await.unwrap().is_done());
        assert!(t.engine_names(node).await.is_empty());
        assert!(t.made(node).await.is_none());
        assert!(
            t.store()
                .get_copy_job(t.tenant(), node)
                .await
                .unwrap()
                .is_none()
        );
    };
    for point in [
        CopyKillPoint::AfterNameBeforeEngine,
        CopyKillPoint::AfterEngineBeforeFinish,
    ] {
        // The server goes on after the hook, and also makes the database after it.
        let at = t.server().pause_next_copy_at(point);
        let node = t.start(CopyJobKind::Copy).await;
        at.reached().await;
        purge(node).await;
        let refused = hook(node).await.unwrap_err();
        assert_eq!(refused.http_status(), 503);
        assert_eq!(t.job(node).await.engine_names.len(), 1);
        at.go_on();
        until("the end of the job", async || {
            t.store()
                .get_copy_job(t.tenant(), node)
                .await
                .unwrap()
                .is_none()
        })
        .await;
        gone(node).await;

        // The server dies, before or after it made the database.
        let node = t.killed(CopyJobKind::Copy, point).await;
        purge(node).await;
        assert!(hook(node).await.is_err());
        t.take_over(&t.other_server(), node).await;
        gone(node).await;
    }
    // The source, which a server may have left closed, was opened each time.
    assert_eq!(t.engine.reopened(), 4);

    // The same for a deleted tenant: a job that runs does not keep the other databases.
    let node = t
        .killed(CopyJobKind::Copy, CopyKillPoint::AfterEngineBeforeFinish)
        .await;
    let all = t
        .other_server()
        .deliver_hook(
            DeliveryId::new(),
            HookDelivery {
                hook: HookKind::TenantDeleted,
                tenant_id: t.tenant(),
                node_id: None,
                seq: None,
                target_node_id: None,
                data: None,
                by: t.a.actor.into(),
                at: crate::now(),
            },
        )
        .await;
    assert_eq!(all.unwrap_err().http_status(), 503);
    assert!(t.made(t.src).await.is_none());
    assert_eq!(t.job(node).await.engine_names.len(), 1);
}

/// The sweep of unknown engine databases counts and names them, and drops nothing by default.
/// When the owner turned the drops on, it drops only what it is sure about.
#[tokio::test]
async fn unknown_engine_databases_are_reported_and_dropped_only_when_sure() {
    assert_eq!(Orphans::setting(None).unwrap(), Orphans::Report);
    assert_eq!(Orphans::setting(Some("")).unwrap(), Orphans::Report);
    assert_eq!(Orphans::setting(Some("report")).unwrap(), Orphans::Report);
    assert_eq!(Orphans::setting(Some("drop")).unwrap(), Orphans::Drop);
    assert!(Orphans::setting(Some("on")).is_err());

    let t = T::new().await;
    let plain = t.stray(NodeId::new()).await;
    let marked = t.stray(NodeId::new()).await;
    t.engine.mark_in_use(&marked).await.unwrap();
    // Of a node that is being made, as a copy of the previous release.
    let making = t.copy().await;
    let made_now = t.stray(making).await;
    // Of a node that has its database: a restore in place makes another one, and a server of the
    // release before writes the row of its copy at any time.
    let restored = t.stray(t.source("Restoring").await).await;
    // Of a tenant that this platform does not know (another platform on the same cluster).
    let key =
        t.w.s
            .tenant_keys
            .engine_key(t.tenant(), None)
            .await
            .unwrap();
    let foreign = t
        .engine
        .create_database(
            &NewDatabase {
                tenant_id: Uuid::now_v7(),
                node_id: Uuid::now_v7(),
                engine_version: "3".into(),
                extensions: Vec::new(),
                engine_name: None,
            },
            &key,
        )
        .await
        .unwrap()
        .database;
    // A running job names this one.
    let node = t
        .killed(CopyJobKind::Branch, CopyKillPoint::AfterEngineBeforeFinish)
        .await;
    let running = t.engine_names(node).await;
    let mut all = [&plain, &marked, &made_now, &restored, &foreign]
        .map(|d| d.engine_name.clone())
        .to_vec();
    all.sort();
    let names = |dbs: &[DatabaseRef]| {
        let mut n: Vec<String> = dbs.iter().map(|d| d.engine_name.clone()).collect();
        n.sort();
        n
    };
    let db = &t.w.s.databases;

    // The default: the report, however long they are there.
    let mut sweep = OrphanSweep::new(Orphans::default());
    sweep.min_age = Duration::ZERO;
    for _ in 0..3 {
        let round = db.sweep_orphan_databases(&mut sweep).await.unwrap();
        assert_eq!(names(&round.found), all);
        assert!(round.dropped.is_empty());
    }

    // The drops: not at the first look, and not before the age.
    let mut sweep = OrphanSweep::new(Orphans::Drop);
    for _ in 0..2 {
        let round = db.sweep_orphan_databases(&mut sweep).await.unwrap();
        assert!(round.dropped.is_empty());
    }
    let mut sweep = OrphanSweep::new(Orphans::Drop);
    sweep.min_age = Duration::ZERO;
    let round = db.sweep_orphan_databases(&mut sweep).await.unwrap();
    assert!(round.dropped.is_empty());
    let round: OrphanRound = db.sweep_orphan_databases(&mut sweep).await.unwrap();
    assert_eq!(round.dropped, std::slice::from_ref(&plain));
    let round = db.sweep_orphan_databases(&mut sweep).await.unwrap();
    assert!(round.dropped.is_empty());
    all.retain(|n| *n != plain.engine_name);
    assert_eq!(names(&round.found), all);
    assert_eq!(t.engine_names(node).await, running);
    assert_eq!(t.emails(t.src).await.len(), 1);
}

/// Only the mark protects a database when the platform's database went back to a time without its
/// row and its node. So a restore into a new node sets it, and the hourly look sets it where a
/// server stopped before it did, or where an earlier release made the database.
#[tokio::test]
async fn a_database_that_was_handed_out_is_never_dropped_as_unknown() {
    use crate::databases::backups::{CreatePoint, RestoreRequest, Target};
    let t = T::new().await;
    let db = &t.w.s.databases;
    let unmarked = async |node| {
        let name = t.made(node).await.unwrap().engine_name;
        !t.engine.unmarked(&[name]).await.unwrap().is_empty()
    };
    let point = CreatePoint {
        label: "Now".into(),
    };
    let point = db.create_restore_point(&t.a, t.src, point).await.unwrap();
    let request = RestoreRequest {
        at: None,
        restore_point_id: Some(point.value.id),
        target: Target::NewNode,
        name: None,
    };
    let restored = db.restore_database(&t.a, t.src, request, "").await.unwrap();
    let restored = restored.value.node.id;
    until("the restore", async || {
        t.state(restored).await == ProviderState::Ready
    })
    .await;
    assert!(!unmarked(restored).await);

    let killed = t
        .killed(CopyJobKind::Copy, CopyKillPoint::AfterFinishBeforeMark)
        .await;
    assert!(unmarked(killed).await);
    let mut sweep = OrphanSweep::new(Orphans::Report);
    let round = db.sweep_orphan_databases(&mut sweep).await.unwrap();
    assert_eq!(round, OrphanRound::default());
    assert!(!unmarked(killed).await);

    let mut lost = Vec::new();
    for node in [restored, killed] {
        lost.push(t.made(node).await.unwrap().engine_name);
        // Without the row, the purge of the node leaves the engine database.
        t.store().delete(t.tenant(), node).await.unwrap();
        t.w.s.nodes.trash(&t.a, node, None).await.unwrap();
        t.w.s.nodes.purge(&t.a, node).await.unwrap();
        t.deliver().await;
        assert!(
            t.w.s
                .typed_nodes
                .get(t.tenant(), node)
                .await
                .unwrap()
                .is_none()
        );
    }
    lost.sort();
    let mut sweep = OrphanSweep::new(Orphans::Drop);
    sweep.min_age = Duration::ZERO;
    for _ in 0..3 {
        let round = db.sweep_orphan_databases(&mut sweep).await.unwrap();
        assert!(round.dropped.is_empty());
        let mut found: Vec<_> = round.found.into_iter().map(|d| d.engine_name).collect();
        found.sort();
        assert_eq!(found, lost);
    }
}

/// During a rolling release a server of the previous one answers the `purged` hook and writes its
/// row after it: the running job keeps the hidden tombstone, so the row fits. The end of the job
/// drops that database too.
#[tokio::test]
async fn a_late_row_of_the_previous_release_does_not_outlive_the_purge() {
    let t = T::new().await;
    let node = t
        .killed(CopyJobKind::Copy, CopyKillPoint::AfterEngineBeforeFinish)
        .await;
    let old = t.stray(node).await;
    t.w.s.nodes.trash(&t.a, node, None).await.unwrap();
    t.w.s.nodes.purge(&t.a, node).await.unwrap();
    let late = DatabaseRow {
        engine_name: old.engine_name,
        ..row(t.tenant(), node, EngineKind::Sqlite)
    };
    t.store().insert(&late, &[]).await.unwrap();
    assert_eq!(t.engine_names(node).await.len(), 2);
    t.take_over(&t.other_server(), node).await;
    assert!(t.engine_names(node).await.is_empty());
    assert!(t.made(node).await.is_none());
    let job = t.store().get_copy_job(t.tenant(), node).await.unwrap();
    assert!(job.is_none());
}

// ------------------------------------------------------------------------------ the source

/// DB-5: the next try opens the source again (a server that died during the copy left it closed
/// for connections), and only while it holds the source's lock and no restore of it runs.
#[tokio::test]
async fn the_source_is_opened_again_only_when_nothing_else_uses_it() {
    let t = T::new().await;
    let node = t
        .killed(CopyJobKind::Branch, CopyKillPoint::BeforeEngine)
        .await;
    assert_eq!(t.engine.reopened(), 0);
    let other = t.other_server();
    // A restore of the source that is not finished: its own recovery opens the source.
    t.store().set_restoring(t.tenant(), t.src, true);
    t.take_over(&other, node).await;
    assert_eq!(t.engine.reopened(), 0);
    assert_eq!(t.state(node).await, ProviderState::Provisioning);
    t.store().set_restoring(t.tenant(), t.src, false);
    // A migration, a copy or a restore holds the lock.
    let lock = t
        .store()
        .lock_migrations(t.tenant(), t.src, MINUTE)
        .await
        .unwrap();
    t.store().expire_copy_lease(t.tenant(), node);
    let tasks = other.take_over_copy_jobs().await.unwrap();
    assert_eq!(tasks.len(), 1);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(t.engine.reopened(), 0);
    lock.release().await;
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(t.engine.reopened(), 1);
    t.assert_ready(node).await;
}

/// A server whose connection to the source's lock broke does not open the source, and does not
/// commit a copy: another server may work on the source.
#[tokio::test]
async fn a_server_that_lost_the_lock_of_the_source_stops() {
    let t = T::new().await;
    let src = t.made(t.src).await.unwrap();
    let mut lock = t
        .store()
        .lock_migrations(t.tenant(), t.src, MINUTE)
        .await
        .unwrap();
    let deps = t.deps(1);
    crate::databases::provider::reopen_source(&deps, &src, &mut lock)
        .await
        .unwrap();
    assert_eq!(t.engine.reopened(), 1);
    t.store().lose_migration_lock(t.tenant(), t.src);
    assert!(
        crate::databases::provider::reopen_source(&deps, &src, &mut lock)
            .await
            .is_err()
    );
    assert_eq!(t.engine.reopened(), 1);

    for kind in [CopyJobKind::Copy, CopyJobKind::Branch] {
        let at = t
            .server()
            .pause_next_copy_at(CopyKillPoint::AfterEngineBeforeFinish);
        let node = t.start(kind).await;
        at.reached().await;
        t.store().lose_migration_lock(t.tenant(), t.src);
        at.go_on();
        until("the end of the try", async || {
            t.job(node).await.claim_token.is_none()
        })
        .await;
        assert!(t.made(node).await.is_none());
        assert!(t.engine_names(node).await.is_empty());
        t.take_over(&t.other_server(), node).await;
        t.assert_ready(node).await;
    }
}

/// A job does not end as failed while its source may still be closed.
#[tokio::test]
async fn a_failed_job_ends_after_its_source_is_open() {
    let t = T::new().await;
    let node = t
        .killed(CopyJobKind::Copy, CopyKillPoint::BeforeEngine)
        .await;
    let other = t.other_server();
    for _ in 1..MAX_COPY_ATTEMPTS {
        other.kill_next_copy_at(CopyKillPoint::BeforeEngine);
        t.take_over(&other, node).await;
    }
    t.store().set_restoring(t.tenant(), t.src, true);
    t.take_over(&other, node).await;
    assert_eq!(t.job(node).await.state, CopyJobState::Running);
    assert_eq!(t.state(node).await, ProviderState::Provisioning);
    t.store().set_restoring(t.tenant(), t.src, false);
    t.take_over(&other, node).await;
    assert_eq!(t.engine.reopened(), 1);
    assert_eq!(t.state(node).await, ProviderState::Failed);
}

/// The person hears `failed` after the last try of the clean-up, and the job goes on until the
/// half copy is gone and the source is open: nothing else knows about them.
#[tokio::test]
async fn a_clean_up_that_fails_goes_on_after_the_failed_report() {
    let t = T::new().await;
    let node = t
        .killed(CopyJobKind::Copy, CopyKillPoint::BeforeEngine)
        .await;
    let other = t.other_server();
    t.store().set_restoring(t.tenant(), t.src, true);
    for _ in 2..MAX_CLEANUP_ATTEMPTS {
        t.take_over(&other, node).await;
        assert_eq!(t.state(node).await, ProviderState::Provisioning);
    }
    for _ in 0..2 {
        t.take_over(&other, node).await;
        assert_eq!(t.state(node).await, ProviderState::Failed);
        let job = t.job(node).await;
        assert_eq!(job.state, CopyJobState::Running);
        assert!(t.store().copy_wait(t.tenant(), node) > 20 * MINUTE);
        // Also when the report was lost.
        let status = t
            .other_server()
            .get_typed_node_status(t.tenant(), node)
            .await
            .unwrap();
        assert_eq!(status.state, ProviderState::Failed);
        assert_eq!(status.reason.as_deref(), Some(REASON_COPY_FAILED));
    }
    t.store().set_restoring(t.tenant(), t.src, false);
    t.take_over(&other, node).await;
    assert_eq!(t.engine.reopened(), 1);
    assert_eq!(t.job(node).await.state, CopyJobState::Failed);
    assert_eq!(t.state(node).await, ProviderState::Failed);
    assert!(t.made(node).await.is_none());
}

// ------------------------------------------------------------------------------- the trash

/// P-20: a database that goes to the trash while it is made ends `suspended`, whenever that is;
/// one that came back before the end is `ready`.
#[tokio::test]
async fn a_copy_trashed_on_the_way_ends_suspended() {
    let t = T::new().await;
    let trash = async |node| {
        t.w.s.nodes.trash(&t.a, node, None).await.unwrap();
        t.deliver().await;
    };
    let restore = async |node| {
        t.w.s
            .nodes
            .restore(&t.a, node, RestoreRequest::default())
            .await
            .unwrap();
        t.deliver().await;
    };
    // Before the copy starts.
    let node = t.copy().await;
    trash(node).await;
    until("the end", async || {
        t.state(node).await != ProviderState::Provisioning
    })
    .await;
    let row = t.typed(node).await;
    assert_eq!(row.state, ProviderState::Suspended);
    assert_eq!(row.reason.as_deref(), Some(REASON_IN_TRASH));
    restore(node).await;
    t.assert_ready(node).await;

    // While the engine works; and between the commit and the report, where the hook finds the
    // node still `provisioning`.
    for point in [
        CopyKillPoint::AfterEngineBeforeFinish,
        CopyKillPoint::AfterFinishBeforeReport,
    ] {
        for back in [false, true] {
            let at = t.server().pause_next_copy_at(point);
            let node = t.start(CopyJobKind::Copy).await;
            at.reached().await;
            trash(node).await;
            if back {
                restore(node).await;
            }
            at.go_on();
            let want = if back {
                ProviderState::Ready
            } else {
                ProviderState::Suspended
            };
            until("the end", async || t.state(node).await == want).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(t.state(node).await, want, "{point:?} {back}");
            if !back {
                restore(node).await;
            }
            t.assert_ready(node).await;
        }
    }

    // The server died; the next one, and the poll of a third one, say the same.
    let node = t
        .killed(CopyJobKind::Copy, CopyKillPoint::AfterEngineBeforeFinish)
        .await;
    trash(node).await;
    assert_eq!(t.state(node).await, ProviderState::Provisioning);
    t.take_over(&t.other_server(), node).await;
    assert_eq!(t.state(node).await, ProviderState::Suspended);
    let node = t
        .killed(CopyJobKind::Copy, CopyKillPoint::AfterFinishBeforeReport)
        .await;
    t.w.s.nodes.trash(&t.a, node, None).await.unwrap();
    let round = t.reconcile(&t.other_server()).await;
    assert_eq!(round.stored, 1);
    assert_eq!(t.state(node).await, ProviderState::Suspended);
}

// ------------------------------------------------------------------------------ the status

/// The report names the manifest version that the database was made from. So a version that was
/// written meanwhile (a stricter class) is still applied.
#[tokio::test]
async fn a_new_database_reports_the_version_it_was_made_from() {
    let t = T::new().await;
    for (kind, point) in [
        (CopyJobKind::Copy, CopyKillPoint::AfterEngineBeforeFinish),
        (CopyJobKind::Branch, CopyKillPoint::AfterEngineBeforeFinish),
    ] {
        let at = t.server().pause_next_copy_at(point);
        let node = t.start(kind).await;
        at.reached().await;
        let v1 = t.typed(node).await.desired_version;
        let write = async |version| {
            let mut m = t
                .store()
                .manifest(t.tenant(), version)
                .await
                .unwrap()
                .unwrap();
            m["data_classes"] = json!({ "main.people.email": "secret" });
            t.store()
                .put_manifest(&t.a, node, &m, None, version, None)
                .await
                .unwrap()
                .value
        };
        let v2 = if kind == CopyJobKind::Branch {
            Some(write(v1).await)
        } else {
            None
        };
        at.go_on();
        until("the end", async || {
            t.state(node).await == ProviderState::Ready
        })
        .await;
        let row = t.typed(node).await;
        assert_eq!(row.observed_version, Some(v1));
        if let Some(v2) = v2 {
            assert_eq!(row.desired_version, v2);
            assert_eq!(t.reconcile(&t.server()).await.applied, 1);
            assert_eq!(t.typed(node).await.observed_version, Some(v2));
        }
    }
    // The same when the server died before its report.
    let node = t
        .killed(CopyJobKind::Copy, CopyKillPoint::AfterFinishBeforeReport)
        .await;
    let v1 = t.typed(node).await.desired_version;
    let m = t.store().manifest(t.tenant(), v1).await.unwrap().unwrap();
    t.store()
        .put_manifest(&t.a, node, &m, None, v1, None)
        .await
        .unwrap();
    t.reconcile(&t.other_server()).await;
    assert_eq!(t.typed(node).await.observed_version, Some(v1));
}

/// Counts the lens rebuilds that must be done now; at the first one the database is busy. A
/// rebuild that may come later always says `Ok`.
#[derive(Default)]
struct Rebuilds(std::sync::atomic::AtomicUsize);

#[async_trait::async_trait]
impl crate::privacy::MaskingRules for Rebuilds {
    async fn classes_changed(&self, _: TenantId, _: NodeId) -> Result<()> {
        Ok(())
    }

    async fn manifest_changed(&self, _: TenantId, _: NodeId) -> Result<()> {
        Ok(())
    }

    async fn manifest_applied(&self, _: TenantId, _: NodeId) -> Result<()> {
        match self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
            0 => Err(Error::Internal("no lens".into())),
            _ => Ok(()),
        }
    }
}

/// A server of the previous release made the database and died before its report: nobody knows
/// from which manifest. The lens is built from the newest one before that version is reported,
/// so a class that became `secret` meanwhile hides its column.
#[tokio::test]
async fn a_database_of_an_unknown_version_gets_the_newest_lens_first() {
    let t = T::new().await;
    let node = t.copy().await;
    let db = t.stray(node).await;
    let made = DatabaseRow {
        engine_name: db.engine_name,
        ..row(t.tenant(), node, EngineKind::Sqlite)
    };
    t.store().insert(&made, &[]).await.unwrap();
    let v1 = t.typed(node).await.desired_version;
    let mut m = t.store().manifest(t.tenant(), v1).await.unwrap().unwrap();
    m["data_classes"] = json!({ "main.people.email": "secret" });
    let v2 = t
        .store()
        .put_manifest(&t.a, node, &m, None, v1, None)
        .await
        .unwrap()
        .value;
    let rules = Arc::new(Rebuilds::default());
    let server = Arc::new(DatabaseProvider::new(ProviderDeps {
        masking: Arc::new(crate::privacy::AllMaskingRules::new(vec![rules.clone()])),
        ..t.deps(i64::MAX)
    }));
    assert_eq!(t.reconcile(&server).await.stored, 0);
    assert_eq!(t.state(node).await, ProviderState::Provisioning);
    assert_eq!(t.reconcile(&server).await.stored, 1);
    let typed = t.typed(node).await;
    assert_eq!(typed.state, ProviderState::Ready);
    assert_eq!(typed.observed_version, Some(v2));
    assert_eq!(rules.0.load(std::sync::atomic::Ordering::SeqCst), 2);
}

/// A short failure of the platform's database when a branch starts costs nothing. A longer one
/// ends the branch as failed at once: nobody makes it, and it must not wait for a day.
#[tokio::test]
async fn a_branch_whose_job_was_not_written_does_not_wait_for_a_day() {
    let t = T::new().await;
    t.store().fail_job_starts(1);
    let node = t.branch("short").await;
    until("the branch", async || {
        t.state(node).await == ProviderState::Ready
    })
    .await;
    t.assert_ready(node).await;

    t.store().fail_job_starts(usize::MAX);
    let node = t.branch("long").await;
    let typed = t.typed(node).await;
    assert_eq!(typed.state, ProviderState::Failed);
    assert_eq!(typed.reason.as_deref(), Some(REASON_BRANCH_FAILED));
    assert_eq!(typed.message.as_deref(), Some(MESSAGE_BRANCH_FAILED));
    let job = t.store().get_copy_job(t.tenant(), node).await.unwrap();
    assert!(job.is_none());
}

/// DB-4: the size of the source counts again under its lock, right before the copy. DB-10: the
/// text of a lost branch says what to do.
#[tokio::test]
async fn a_source_that_grew_too_large_gives_no_branch() {
    let t = T::new().await;
    let small = Arc::new(DatabaseProvider::new(t.deps(1)));
    let service = crate::databases::DatabaseService::new(crate::databases::DatabaseDeps {
        provider: small,
        ..t.w.s.databases.deps().clone()
    });
    let node = service
        .create_branch(
            &t.a,
            t.src,
            CreateBranch {
                name: "too_big".into(),
                data: DataCopy::Full,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .node
        .id;
    let db = settled(&t.w.s, &t.a, node).await;
    assert_eq!(db.status.state, ProviderState::Failed);
    assert_eq!(db.status.reason.as_deref(), Some(REASON_BRANCH_FAILED));
    assert_eq!(db.status.message.as_deref(), Some(MESSAGE_BRANCH_TOO_LARGE));
    assert_eq!(t.job(node).await.attempts, 1);
    assert!(t.engine_names(node).await.is_empty());

    let version = t.typed(t.src).await.desired_version;
    let manifest = t
        .store()
        .manifest(t.tenant(), version)
        .await
        .unwrap()
        .unwrap();
    let manifest = crate::databases::branches::branch_manifest(&manifest, t.src, version);
    let lost =
        t.w.s
            .nodes
            .create_typed_child(
                &t.a,
                NewTyped {
                    parent_id: t.src,
                    name: "lost".into(),
                    node_type: NODE_TYPE.into(),
                    provider: PROVIDER_ID.into(),
                    manifest: manifest.clone(),
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value;
    t.store()
        .created(&lost, lost.head_version.unwrap(), &manifest);
    t.w.handles
        .typed
        .age(t.tenant(), lost.id, NO_JOB_GRACE + MINUTE);
    assert_eq!(t.reconcile(&t.server()).await.failed, 1);
    let typed = t.typed(lost.id).await;
    assert_eq!(typed.state, ProviderState::Failed);
    assert_eq!(typed.message.as_deref(), Some(MESSAGE_BRANCH_FAILED));
}

// ------------------------------------------------------------------------------ the stores

/// The holder of the job, and one that lost it: the second one can change nothing. The same
/// calls on both stores; `expire` ends the lease by the store's clock.
async fn fencing(
    store: &dyn DatabaseStore,
    new: &NewCopyJob,
    db: &DatabaseRow,
    expire: impl AsyncFn(),
) {
    let (t, n) = (new.tenant_id, new.node_id);
    let claimed = |c| match c {
        ClaimOutcome::Claimed { job, claim_token } => (job, claim_token),
        other => panic!("not claimed: {other:?}"),
    };
    let unknown = NewCopyJob {
        node_id: NodeId::new(),
        ..new.clone()
    };
    assert!(matches!(
        store.start_or_claim_copy_job(&unknown, MINUTE).await,
        Ok(ClaimOutcome::Missing)
    ));
    assert!(matches!(
        store.claim_expired_copy_job(t, n, MINUTE).await,
        Ok(ClaimOutcome::Missing)
    ));
    let (job, first) = claimed(store.start_or_claim_copy_job(new, MINUTE).await.unwrap());
    assert_eq!((job.attempts, job.lease_live), (1, true));
    assert!(job.engine_names.is_empty());
    for busy in [
        store.start_or_claim_copy_job(new, MINUTE).await.unwrap(),
        store.claim_expired_copy_job(t, n, MINUTE).await.unwrap(),
    ] {
        assert!(matches!(busy, ClaimOutcome::Busy(_)));
    }
    assert!(store.expired_copy_jobs(10).await.unwrap().is_empty());
    assert!(
        store
            .add_copy_engine_name(t, n, first, &db.cluster, "d_0000000000000001")
            .await
            .unwrap()
    );
    let made = CopyMade {
        version: new.version_id,
        message: Some("left out"),
    };
    let lost = async |token| {
        assert!(!store.renew_copy_lease(t, n, token, MINUTE).await.unwrap());
        assert!(
            !store
                .add_copy_engine_name(t, n, token, &db.cluster, "d_0000000000000009")
                .await
                .unwrap()
        );
        assert_eq!(
            store
                .finish_copy_job(token, db, &[], &[], CopyFinish::Empty, made)
                .await
                .unwrap(),
            FinishOutcome::LeaseLost
        );
        for stop in [
            CopyStop::Again(MINUTE),
            CopyStop::MadeElsewhere,
            CopyStop::Failed {
                reason: "copy_failed",
                message: "x",
            },
        ] {
            assert!(!store.stop_copy_job(t, n, token, stop).await.unwrap());
        }
        assert!(!store.delete_copy_job(t, n, Some(token)).await.unwrap());
        assert!(!store.delete_copy_job(t, n, None).await.unwrap());
        assert!(store.get(t, n).await.unwrap().is_none());
    };
    // The lease ran out: the holder is fenced before anybody else has the job.
    expire().await;
    lost(first).await;
    assert_eq!(store.expired_copy_jobs(10).await.unwrap(), [(t, n)]);
    let (job, second) = claimed(store.claim_expired_copy_job(t, n, MINUTE).await.unwrap());
    assert_eq!(job.attempts, 2);
    assert_eq!(job.engine_names, ["d_0000000000000001"]);
    lost(first).await;
    // It gives the job back: nobody holds it, and it is not due before its wait ends.
    assert!(
        store
            .stop_copy_job(t, n, second, CopyStop::Again(MINUTE))
            .await
            .unwrap()
    );
    lost(second).await;
    let waiting = store.get_copy_job(t, n).await.unwrap().unwrap();
    assert_eq!(waiting.state, CopyJobState::Running);
    assert_eq!((waiting.claim_token, waiting.lease_live), (None, true));
    assert!(store.expired_copy_jobs(10).await.unwrap().is_empty());
    expire().await;
    let (_, third) = claimed(store.start_or_claim_copy_job(new, MINUTE).await.unwrap());
    assert!(
        store
            .add_copy_engine_name(t, n, third, &db.cluster, &db.engine_name)
            .await
            .unwrap()
    );
    assert!(store.renew_copy_lease(t, n, third, MINUTE).await.unwrap());
    let known = store.known_engine_names().await.unwrap();
    assert!(known.contains(&"d_0000000000000001".to_string()));
    assert_eq!(
        store
            .finish_copy_job(third, db, &[], &[], CopyFinish::Empty, made)
            .await
            .unwrap(),
        FinishOutcome::Committed
    );
    assert_eq!(
        store.get(t, n).await.unwrap().unwrap().engine_name,
        db.engine_name
    );
    let done = store.get_copy_job(t, n).await.unwrap().unwrap();
    assert_eq!((done.state, done.claim_token), (CopyJobState::Ready, None));
    assert_eq!(done.made_version, Some(new.version_id));
    assert_eq!(done.message.as_deref(), Some("left out"));
    assert_eq!(done.engine_names.len(), 2);
    // Only the row names a database now.
    assert_eq!(
        store.known_engine_names().await.unwrap(),
        std::slice::from_ref(&db.engine_name)
    );
    assert!(!store.renew_copy_lease(t, n, third, MINUTE).await.unwrap());
    assert!(matches!(
        store.start_or_claim_copy_job(new, MINUTE).await,
        Ok(ClaimOutcome::Finished(_))
    ));
    // The job goes with the database, or alone once it ended.
    assert!(store.delete(t, n).await.unwrap().is_some());
    assert!(store.get_copy_job(t, n).await.unwrap().is_none());
    assert!(store.delete_copy_job(t, n, None).await.unwrap());
    let (_, token) = claimed(store.start_or_claim_copy_job(new, MINUTE).await.unwrap());
    let failed = CopyStop::Failed {
        reason: "copy_failed",
        message: "x",
    };
    assert!(store.stop_copy_job(t, n, token, failed).await.unwrap());
    assert!(!store.delete_copy_job(t, n, Some(token)).await.unwrap());
    assert!(store.delete_copy_job(t, n, None).await.unwrap());
    let (_, token) = claimed(store.start_or_claim_copy_job(new, MINUTE).await.unwrap());
    assert!(store.delete_copy_job(t, n, Some(token)).await.unwrap());
    assert!(store.get_copy_job(t, n).await.unwrap().is_none());
}

fn empty_job(t: TenantId, n: NodeId, v: VersionId, user: UserId) -> NewCopyJob {
    NewCopyJob {
        tenant_id: t,
        node_id: n,
        kind: CopyJobKind::Empty,
        source_node_id: None,
        data: None,
        version_id: v,
        delivery_id: None,
        actor: Actor::user(user),
    }
}

#[tokio::test]
async fn memory_jobs_are_fenced_by_their_lease() {
    let t = T::new().await;
    let node = t.copy().await;
    let version = t.typed(node).await.desired_version;
    t.store().delete(t.tenant(), t.src).await.unwrap();
    fencing(
        t.store(),
        &empty_job(t.tenant(), node, version, t.w.alice),
        &row(t.tenant(), node, EngineKind::Sqlite),
        async || t.store().expire_copy_lease(t.tenant(), node),
    )
    .await;
}

async fn owner(pool: &sqlx::PgPool, t: TenantId, n: NodeId) -> UserId {
    let mut tx = crate::journal::postgres::begin_tenant(pool, t)
        .await
        .unwrap();
    let id = sqlx::query_scalar("select owner_id from nodes where tenant_id = $1 and id = $2")
        .bind(t)
        .bind(n)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    UserId(id)
}

async fn expire(pool: &sqlx::PgPool, t: TenantId, n: NodeId) {
    let mut tx = crate::journal::postgres::begin_tenant(pool, t)
        .await
        .unwrap();
    let done = sqlx::query(
        "update database_copy_jobs set lease_until = clock_timestamp() - interval '1 second' \
         where tenant_id = $1 and node_id = $2",
    )
    .bind(t)
    .bind(n)
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(done.rows_affected(), 1);
    tx.commit().await.unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_jobs_are_fenced_by_their_lease(pool: sqlx::PgPool) {
    let store = PgDatabaseStore::new(pool.clone());
    let (t, n, v) = seed_pg_database(&pool, "postgres").await;
    let user = owner(&pool, t, n).await;
    fencing(
        &store,
        &empty_job(t, n, v, user),
        &row(t, n, EngineKind::Postgres),
        async || expire(&pool, t, n).await,
    )
    .await;
}

/// Every server asks for the due jobs every few seconds, over all tenants: the query reads the
/// index of the running jobs and never the ended ones.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_due_jobs_come_from_the_index(pool: sqlx::PgPool) {
    let mut tx = pool.begin().await.unwrap();
    for setting in ["ruum.system", "enable_seqscan"] {
        let value = if setting == "ruum.system" {
            "on"
        } else {
            "off"
        };
        sqlx::query("select set_config($1, $2, true)")
            .bind(setting)
            .bind(value)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("explain {DUE_JOBS}")))
        .bind(4_i64)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
    let plan = plan.join("\n");
    assert!(plan.contains("database_copy_jobs_due_idx"), "{plan}");
    assert!(
        plan.contains("Index Cond: (lease_until <= now())"),
        "{plan}"
    );
    assert!(!plan.contains("Sort"), "{plan}");
}

/// What a server of the previous release does with a purged node: it deletes the `typed_nodes`
/// row and knows no jobs. An ended job goes with it. A running job names a half-made copy, so it
/// stays with the hidden tombstone until a server of this release dropped the copy.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_purge_of_the_previous_release_keeps_a_running_job(pool: sqlx::PgPool) {
    let store = PgDatabaseStore::new(pool.clone());
    for ended in [false, true] {
        let (t, n, v) = seed_pg_database(&pool, "postgres").await;
        let user = owner(&pool, t, n).await;
        let ClaimOutcome::Claimed { claim_token, .. } = store
            .start_or_claim_copy_job(&empty_job(t, n, v, user), MINUTE)
            .await
            .unwrap()
        else {
            panic!("not claimed");
        };
        if ended {
            let stop = CopyStop::MadeElsewhere;
            assert!(store.stop_copy_job(t, n, claim_token, stop).await.unwrap());
        }
        assert!(!store.is_node_purged(t, n).await.unwrap());
        // The purge: the hidden tombstone, with the root of the tenant as its trash root.
        let mut tx = crate::journal::postgres::begin_tenant(&pool, t)
            .await
            .unwrap();
        let trash = "update nodes set trashed_at = now(), trash_root = $3 \
                     where tenant_id = $1 and id = $2";
        let root: Uuid =
            sqlx::query_scalar("select id from nodes where tenant_id = $1 and parent_id is null")
                .bind(t)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        // In the trash alone, it is not purged.
        sqlx::query(trash)
            .bind(t)
            .bind(n)
            .bind(n)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(!store.is_node_purged(t, n).await.unwrap());
        assert!(store.is_node_trashed(t, n).await.unwrap());
        let mut tx = crate::journal::postgres::begin_tenant(&pool, t)
            .await
            .unwrap();
        sqlx::query(trash)
            .bind(t)
            .bind(n)
            .bind(root)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(store.is_node_purged(t, n).await.unwrap());
        if !ended {
            // Nothing is committed for a purged node, also when the holder looked before the purge.
            let made = CopyMade {
                version: v,
                message: None,
            };
            let db = row(t, n, EngineKind::Postgres);
            let finish = CopyFinish::Empty;
            assert_eq!(
                store
                    .finish_copy_job(claim_token, &db, &[], &[], finish, made)
                    .await
                    .unwrap(),
                FinishOutcome::LeaseLost
            );
            assert!(store.get(t, n).await.unwrap().is_none());
        }
        // The hook of the previous release ended.
        let mut tx = crate::journal::postgres::begin_tenant(&pool, t)
            .await
            .unwrap();
        let done = sqlx::query("delete from typed_nodes where tenant_id = $1 and node_id = $2")
            .bind(t)
            .bind(n)
            .execute(&mut *tx)
            .await;
        assert_eq!(done.is_ok(), ended, "{done:?}");
        if ended {
            tx.commit().await.unwrap();
        } else {
            tx.rollback().await.unwrap();
        }
        let left = store.get_copy_job(t, n).await.unwrap();
        assert_eq!(left.is_none(), ended);
        if ended {
            continue;
        }
        // A server of this release ends the job. While the hook still waits, its delivery ends
        // the purge; when the previous release answered it already, the end of the job does.
        let nodes = async || -> i64 {
            let mut tx = crate::journal::postgres::begin_tenant(&pool, t)
                .await
                .unwrap();
            sqlx::query_scalar("select count(*) from nodes where tenant_id = $1 and id = $2")
                .bind(t)
                .bind(n)
                .fetch_one(&mut *tx)
                .await
                .unwrap()
        };
        let hook = Uuid::now_v7();
        let mut tx = crate::journal::postgres::begin_tenant(&pool, t)
            .await
            .unwrap();
        sqlx::query(
            "insert into provider_deliveries (tenant_id, delivery_id, provider, hook, node_id, \
             payload) values ($1, $2, 'ruum.databases', 'purged', $3, '{}')",
        )
        .bind(t)
        .bind(hook)
        .bind(n)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let token = Some(claim_token);
        assert!(store.delete_copy_job(t, n, token).await.unwrap());
        assert_eq!(nodes().await, 1);
        let ClaimOutcome::Claimed { claim_token, .. } = store
            .start_or_claim_copy_job(&empty_job(t, n, v, user), MINUTE)
            .await
            .unwrap()
        else {
            panic!("not claimed");
        };
        let mut tx = crate::journal::postgres::begin_tenant(&pool, t)
            .await
            .unwrap();
        sqlx::query("update provider_deliveries set delivered_at = now() where tenant_id = $1")
            .bind(t)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let token = Some(claim_token);
        // The previous release writes the row of its own copy after the hook ended. The end of the
        // purge fails then and keeps the job, which alone leads to that row; the delete of the row
        // keeps a running job too.
        store
            .insert(&row(t, n, EngineKind::Postgres), &[])
            .await
            .unwrap();
        assert!(store.delete_copy_job(t, n, token).await.is_err());
        assert!(store.delete(t, n).await.unwrap().is_some());
        assert!(store.get_copy_job(t, n).await.unwrap().is_some());
        // An error that may go away keeps the job, so that its next holder ends the purge.
        for stmt in [
            "create function refuse() returns trigger language plpgsql as \
             $$ begin raise exception 'no'; end $$",
            "create trigger refuse before delete on versions \
             for each row execute function refuse()",
        ] {
            sqlx::query(stmt).execute(&pool).await.unwrap();
        }
        assert!(store.delete_copy_job(t, n, token).await.is_err());
        assert!(store.get_copy_job(t, n).await.unwrap().is_some());
        sqlx::query("drop trigger refuse on versions")
            .execute(&pool)
            .await
            .unwrap();
        assert!(store.delete_copy_job(t, n, token).await.unwrap());
        assert_eq!(nodes().await, 0);
    }
}

/// The connection that holds the source's lock breaks during the commit: another server could
/// apply a migration, and the copy would list it without having its schema. Nothing is committed.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_copy_commits_only_while_its_source_is_locked(pool: sqlx::PgPool) {
    let store = PgDatabaseStore::new(pool.clone());
    let (t, n, v) = seed_pg_database(&pool, "postgres").await;
    let user = owner(&pool, t, n).await;
    let source = NodeId::new();
    let new = NewCopyJob {
        kind: CopyJobKind::Copy,
        source_node_id: Some(source),
        data: Some(DataCopy::Full),
        ..empty_job(t, n, v, user)
    };
    let ClaimOutcome::Claimed { claim_token, .. } =
        store.start_or_claim_copy_job(&new, MINUTE).await.unwrap()
    else {
        panic!("not claimed");
    };
    let db = row(t, n, EngineKind::Postgres);
    let finish = async || {
        let mut lock = store.lock_migrations(t, source, MINUTE).await.unwrap();
        let made = CopyMade {
            version: v,
            message: None,
        };
        let history = CopiedHistory::Of(source);
        let finish = CopyFinish::Copy {
            history,
            lock: &mut lock,
        };
        store
            .finish_copy_job(claim_token, &db, &[], &[], finish, made)
            .await
    };
    for stmt in [
        "create function cut() returns trigger language plpgsql as $$ begin \
         perform pg_terminate_backend(pid, 5000) from pg_locks \
         where locktype = 'advisory' and granted and pid <> pg_backend_pid() \
         and database = (select oid from pg_database where datname = current_database()); \
         return new; end $$",
        "create trigger cut before insert on databases for each row execute function cut()",
    ] {
        sqlx::query(stmt).execute(&pool).await.unwrap();
    }
    assert!(finish().await.is_err());
    assert!(store.get(t, n).await.unwrap().is_none());
    let job = store.get_copy_job(t, n).await.unwrap().unwrap();
    assert_eq!(job.state, CopyJobState::Running);
    sqlx::query("drop trigger cut on databases")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(finish().await.unwrap(), FinishOutcome::Committed);
    let refs = store.database_refs().await.unwrap();
    assert_eq!(refs, [db.database_ref()]);
}

/// The tenant filter of every query on the jobs, with row-level security off.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_copy_jobs_filters_by_tenant_without_rls(pool: sqlx::PgPool) {
    for table in [
        "database_copy_jobs",
        "databases",
        "database_roles",
        "typed_nodes",
        "versions",
        "nodes",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "alter table {table} no force row level security"
        )))
        .execute(&pool)
        .await
        .unwrap();
    }
    let store = PgDatabaseStore::new(pool.clone());
    let (a, na, va) = seed_pg_database(&pool, "postgres").await;
    let (b, nb, vb) = seed_pg_database(&pool, "postgres").await;
    let job_a = empty_job(a, na, va, owner(&pool, a, na).await);
    let job_b = empty_job(b, nb, vb, owner(&pool, b, nb).await);
    let ClaimOutcome::Claimed { claim_token, .. } =
        store.start_or_claim_copy_job(&job_a, MINUTE).await.unwrap()
    else {
        panic!("not claimed");
    };
    store.start_or_claim_copy_job(&job_b, MINUTE).await.unwrap();
    // Tenant B sees and changes nothing of tenant A's job, also with its token.
    let as_b = NewCopyJob {
        tenant_id: b,
        ..job_a.clone()
    };
    assert!(matches!(
        store.start_or_claim_copy_job(&as_b, MINUTE).await,
        Ok(ClaimOutcome::Missing)
    ));
    assert!(store.get_copy_job(b, na).await.unwrap().is_none());
    assert!(
        !store
            .renew_copy_lease(b, na, claim_token, MINUTE)
            .await
            .unwrap()
    );
    assert!(
        !store
            .add_copy_engine_name(b, na, claim_token, "dev", "d_0123456789abcdef")
            .await
            .unwrap()
    );
    assert!(
        !store
            .stop_copy_job(b, na, claim_token, CopyStop::MadeElsewhere)
            .await
            .unwrap()
    );
    assert_eq!(
        store
            .finish_copy_job(
                claim_token,
                &row(b, na, EngineKind::Postgres),
                &[],
                &[],
                CopyFinish::Empty,
                CopyMade {
                    version: va,
                    message: None
                },
            )
            .await
            .unwrap(),
        FinishOutcome::LeaseLost
    );
    store
        .delete_copy_job(b, na, Some(claim_token))
        .await
        .unwrap();
    assert!(!store.is_node_trashed(b, na).await.unwrap());
    let list = store.list_copy_jobs_tenant(b).await.unwrap();
    assert_eq!(list.iter().map(|j| j.node_id).collect::<Vec<_>>(), [nb]);
    expire(&pool, a, na).await;
    assert!(matches!(
        store.claim_expired_copy_job(b, na, MINUTE).await,
        Ok(ClaimOutcome::Missing)
    ));
    let still = store.get_copy_job(a, na).await.unwrap().unwrap();
    assert_eq!(still.state, CopyJobState::Running);
    assert_eq!(still.claim_token, Some(claim_token));
    assert!(still.engine_names.is_empty());
}

/// A status check or the reconciler never turns `updating` into `ready`
/// while masking views are unbuilt (`lens_pending`) or while a migration holds its lock, across
/// two servers and after a restart; once a server that died no longer holds the lock, the
/// existing sweeps end `updating` so no database stays `updating` forever (card DBSAFE).
#[tokio::test]
async fn reconciler_preserves_updating_during_migration_and_lens_rebuild_across_servers() {
    let t = T::new().await;
    let node = t.src;
    let tenant = t.tenant();
    let other = t.other_server();
    let db = &t.w.s.databases;

    // 1. Masking views unbuilt (`lens_pending`): neither `get_typed_node_status` nor `reconcile`
    // on either server turns `updating / lens_rebuild` into `ready`.
    t.store()
        .set_database_lens_pending(tenant, node, true)
        .await
        .unwrap();
    db.mark_updating(
        tenant,
        node,
        crate::databases::migrations::REASON_LENS_REBUILD,
    )
    .await
    .unwrap();
    for server in [t.server(), other.clone()] {
        let got = server.get_typed_node_status(tenant, node).await.unwrap();
        assert_eq!(got.state, ProviderState::Updating);
        assert_eq!(
            got.reason.as_deref(),
            Some(crate::databases::migrations::REASON_LENS_REBUILD)
        );
        t.reconcile(&server).await;
        assert_eq!(t.state(node).await, ProviderState::Updating);
    }

    // 2. Active migration holding the migration lock: `updating / migration` stays `updating`
    // on both servers even when `lens_pending` is false.
    t.store()
        .set_database_lens_pending(tenant, node, false)
        .await
        .unwrap();
    let lock = t
        .store()
        .lock_migrations(tenant, node, MINUTE)
        .await
        .unwrap();
    db.mark_updating(tenant, node, crate::databases::migrations::REASON_MIGRATION)
        .await
        .unwrap();
    for server in [t.server(), other.clone()] {
        let got = server.get_typed_node_status(tenant, node).await.unwrap();
        assert_eq!(got.state, ProviderState::Updating);
        assert_eq!(
            got.reason.as_deref(),
            Some(crate::databases::migrations::REASON_MIGRATION)
        );
        t.reconcile(&server).await;
        assert_eq!(t.state(node).await, ProviderState::Updating);
    }

    // The sweep leaves the mark of a schema change that runs now to that run.
    t.store()
        .set_database_lens_pending(tenant, node, true)
        .await
        .unwrap();
    assert_eq!(db.sweep_lens_rebuilds().await.unwrap(), 0);
    assert!(t.store().has_lens_pending(tenant, node).await.unwrap());
    assert_eq!(t.state(node).await, ProviderState::Updating);
    t.store()
        .set_database_lens_pending(tenant, node, false)
        .await
        .unwrap();

    // 3. Server died without leaving `lens_pending` (lock released): the reconciler returns the
    // database to `ready`.
    lock.release().await;
    t.reconcile(&other).await;
    assert_eq!(t.state(node).await, ProviderState::Ready);

    // 4. Server died mid-migration with `lens_pending` set (lock released): reconciler keeps
    // `updating` until the lens sweeper rebuilds the views and returns the database to `ready`.
    t.store()
        .set_database_lens_pending(tenant, node, true)
        .await
        .unwrap();
    db.mark_updating(tenant, node, crate::databases::migrations::REASON_MIGRATION)
        .await
        .unwrap();
    t.reconcile(&other).await;
    assert_eq!(t.state(node).await, ProviderState::Updating);
    assert_eq!(db.sweep_lens_rebuilds().await.unwrap(), 1);
    assert!(!t.store().has_lens_pending(tenant, node).await.unwrap());
    assert_eq!(t.state(node).await, ProviderState::Ready);
}

/// The same on the Postgres store: a second provider sharing the Postgres store
/// preserves `updating` while `lens_pending` is set or while the advisory migration lock is held,
/// and ends `updating` via the reconciler once the lock is released without `lens_pending`.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_reconciler_preserves_updating_and_recovers_after_crash(pool: sqlx::PgPool) {
    use crate::providers::store::TypedNodeStore;
    let store = Arc::new(crate::databases::PgDatabaseStore::new(pool.clone()));
    let typed = Arc::new(crate::providers::postgres::PgTypedNodeStore::new(
        pool.clone(),
    ));
    let columns = Arc::new(crate::databases::classes::postgres::PgColumnStore::new(
        pool.clone(),
    ));
    let (tenant, node, ver) = seed_pg_database(&pool, "postgres").await;
    let db_row = row(tenant, node, EngineKind::Postgres);
    store.insert(&db_row, &[]).await.unwrap();

    let mk_provider = || {
        let deps = ProviderDeps {
            engines: Engines::memory(),
            keys: Arc::new(crate::privacy::keys::TenantKeys::new(
                Arc::new(crate::privacy::keys::MemoryTenantKeyStore::new()),
                Arc::new(crate::privacy::keys::LocalKekWrapper::from_bytes(
                    &[7u8; 32],
                )),
            )),
            store: store.clone(),
            typed: typed.clone(),
            platform: Arc::new(StoreReports::new(typed.clone(), Arc::new(NoPlatformCalls))),
            masking: Arc::new(crate::privacy::RecordingMaskingRules::new()),
            columns: columns.clone(),
            max_branch_source_bytes: DatabaseSettings::default().max_branch_source_bytes,
        };
        Arc::new(DatabaseProvider::new(deps))
    };
    let server_b = mk_provider();
    let mut reg = ProviderRegistry::new();
    reg.register(server_b.clone()).unwrap();
    let reconciler = Reconciler::new(typed.clone(), Arc::new(reg)).settled(Duration::ZERO);

    let report = |state: ProviderState, generation: i64, reason: Option<&str>| {
        crate::providers::ProviderStatus {
            node_id: node,
            state,
            generation,
            observed_version_id: Some(ver),
            reason: reason.map(str::to_string),
            message: None,
            detail: None,
            export: None,
            at: crate::now(),
        }
    };

    // Start ready, then mark `updating / lens_rebuild` with `lens_pending = true`.
    typed
        .report(tenant, &report(ProviderState::Ready, 1, None))
        .await
        .unwrap();
    store
        .set_database_lens_pending(tenant, node, true)
        .await
        .unwrap();
    typed
        .report(
            tenant,
            &report(
                ProviderState::Updating,
                2,
                Some(crate::databases::migrations::REASON_LENS_REBUILD),
            ),
        )
        .await
        .unwrap();
    reconciler.run_once().await.unwrap();
    assert_eq!(
        typed.get(tenant, node).await.unwrap().unwrap().state,
        ProviderState::Updating
    );

    // Clear `lens_pending`, hold advisory migration lock, mark `updating / migration`.
    store
        .set_database_lens_pending(tenant, node, false)
        .await
        .unwrap();
    let lock = store.lock_migrations(tenant, node, MINUTE).await.unwrap();
    assert!(store.migration_lock_held(tenant, node).await.unwrap());
    typed
        .report(
            tenant,
            &report(
                ProviderState::Updating,
                3,
                Some(crate::databases::migrations::REASON_MIGRATION),
            ),
        )
        .await
        .unwrap();
    reconciler.run_once().await.unwrap();
    assert_eq!(
        typed.get(tenant, node).await.unwrap().unwrap().state,
        ProviderState::Updating
    );

    // Releasing the lock (server died without leaving `lens_pending`) lets reconciler end
    // `updating` back to `ready`.
    lock.release().await;
    assert!(!store.migration_lock_held(tenant, node).await.unwrap());
    reconciler.run_once().await.unwrap();
    assert_eq!(
        typed.get(tenant, node).await.unwrap().unwrap().state,
        ProviderState::Ready
    );
}
