//! An app in the trash runs nowhere, and nothing that may not run gets a request, an instance or a
//! token (card TRASHSTOP): [`crate::apps::run_gate`] and [`crate::apps::stops`] with the directory,
//! on the memory store and on Postgres.

use super::*;
use crate::apps::provider::{LifecycleHook, PurgeHook};
use crate::apps::stops::StopHook;
use crate::apps::store::memory::MemoryAppStore;
use crate::apps::store::postgres::PgAppStore;
use crate::providers::ProviderState;
use crate::runtime::RunTokens;

type SetTrash = Box<dyn Fn(bool) -> BoxFuture<'static, ()> + Send + Sync>;

/// Replicas whose app a test can put in the trash.
pub(super) struct Trash {
    pub(super) r: Replicas,
    set: SetTrash,
}

impl Trash {
    pub(super) async fn trash(&self) {
        (self.set)(true).await;
    }

    pub(super) async fn restore(&self) {
        (self.set)(false).await;
    }

    /// The hooks of a server that knows nothing of the instances.
    fn hook(&self) -> StopHook {
        let last = self.r.stores.len() - 1;
        StopHook::new(self.r.stores[last].clone(), self.r.driver.clone())
    }

    pub(super) fn cap(&self, stops: impl Fn(RecordEnv) -> bool + Send + Sync + 'static) {
        *self.r.caps.lock().unwrap() = Some(Arc::new(move |_, env| stops(env)));
    }

    pub(super) fn uncap(&self) {
        *self.r.caps.lock().unwrap() = None;
    }

    pub(super) async fn trashed_hook(&self) -> Result<()> {
        self.hook().app_trashed(self.r.tenant, self.r.app).await
    }

    pub(super) async fn purged_hook(&self) -> Result<()> {
        self.hook().app_purged(self.r.tenant, self.r.app).await
    }

    /// Every instance of `row` that has not ended.
    pub(super) async fn running(&self, row: &DeploymentRow) -> Vec<InstanceId> {
        self.r.driver.instances_of(&identity_of(row)).await.unwrap()
    }
}

pub(super) async fn in_memory() -> Trash {
    let store = Arc::new(MemoryAppStore::new(None));
    let (t, u, n) = (TenantId::new(), UserId::new(), NodeId::new());
    Trash {
        r: Replicas::new(vec![store.clone()], t, u, n).await,
        set: Box::new(move |on| {
            store.faults.trashed.store(on, Ordering::SeqCst);
            Box::pin(std::future::ready(()))
        }),
    }
}

pub(super) async fn in_postgres(pool: sqlx::PgPool) -> Trash {
    let r = pg_replicas(pool.clone()).await;
    let (tenant, app) = (r.tenant, r.app);
    Trash {
        r,
        set: Box::new(move |on| {
            let pool = pool.clone();
            Box::pin(async move {
                let mut tx = pool.begin().await.unwrap();
                sqlx::query("set local ruum.system = 'on'")
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                sqlx::query(
                    "update nodes set trashed_at = case when $3 then now() end, \
                     trash_root = case when $3 then id end where tenant_id = $1 and id = $2",
                )
                .bind(tenant)
                .bind(app)
                .bind(on)
                .execute(&mut *tx)
                .await
                .unwrap();
                tx.commit().await.unwrap();
            })
        }),
    }
}

/// Each function as a test on the memory store and on Postgres.
macro_rules! on_both {
    ($($name:ident),* $(,)?) => {$(
        mod $name {
            #[tokio::test]
            async fn in_memory() {
                super::$name(super::in_memory().await).await;
            }

            #[sqlx::test(migrations = "../../migrations")]
            async fn in_postgres(pool: sqlx::PgPool) {
                super::$name(super::in_postgres(pool).await).await;
            }
        }
    )*};
}
pub(super) use on_both;

on_both!(
    the_trash_stops_the_live_instance_and_the_previews,
    the_sweep_of_another_server_stops_an_app_in_the_trash,
    a_stop_that_fails_is_tried_again,
    a_purge_waits_until_everything_stopped,
    a_purge_waits_for_a_start,
    a_start_during_the_trash_stops_itself,
    an_app_in_the_trash_gets_no_token,
    a_late_trash_hook_leaves_a_restored_app_alone,
    the_cap_of_the_previews_stops_the_previews_only,
    a_cap_stops_a_restored_app_and_one_with_only_previews,
    a_start_before_a_release_stops_with_its_app,
    the_sweep_ends_what_a_lost_start_before_a_release_left,
    the_sweep_leaves_a_release_that_was_written_meanwhile,
    a_gate_admits_what_the_rule_admits,
);

fn preview(row: &DeploymentRow) -> UpstreamQuery {
    query(row, AppEnv::Preview)
}

fn live(row: &DeploymentRow) -> UpstreamQuery {
    query(row, AppEnv::Live)
}

/// The hook runs in a server that did not start the instances. It also stops one that no slot
/// names. After the restore, the next visit starts a new instance.
async fn the_trash_stops_the_live_instance_and_the_previews(t: Trash) {
    let r = &t.r;
    let d = r.replica(0, None);
    let v1 = r.release(None, ReleaseKind::Publish, None).await;
    let (p1, p2) = (r.row().await, r.row().await);
    let ids = [r.serve(&d, &v1).await, r.serve(&d, &p1).await];
    let unnamed = r
        .driver
        .start(spec_for(identity_of(&p2), Vec::new()))
        .await
        .unwrap()
        .id;
    t.trash().await;
    let starts = r.starts();
    t.trashed_hook().await.unwrap();
    for id in ids.into_iter().chain([unnamed]) {
        assert_eq!(r.state(id).await, InstanceState::Stopped);
    }
    for q in [live(&v1), preview(&p1), preview(&p2)] {
        assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::NotRunning);
        assert!(!d.active(&q).await.unwrap());
    }
    assert_eq!(r.starts(), starts);
    assert_eq!(r.slot_instance(&v1).await, None);
    assert_eq!(r.slot_instance(&p1).await, None);

    t.restore().await;
    let again = r.serve(&d, &v1).await;
    assert_ne!(again, ids[0]);
    assert_eq!(r.starts(), starts + 1);
}

/// The hook did not run: the sweep of a server that started nothing stops the instances, and so
/// does the sweep of the one that holds them.
async fn the_sweep_of_another_server_stops_an_app_in_the_trash(t: Trash) {
    let r = &t.r;
    let d = r.replica(0, None);
    let v1 = r.release(None, ReleaseKind::Publish, None).await;
    let p1 = r.row().await;
    let ids = [r.serve(&d, &v1).await, r.serve(&d, &p1).await];
    let other = r.replica(1, None);
    assert_eq!(other.sweep().await, 0);
    t.trash().await;
    assert_eq!(other.sweep().await, 2);
    for id in ids {
        assert_eq!(r.state(id).await, InstanceState::Stopped);
    }
    assert_eq!(r.slot_instance(&v1).await, None);
    t.restore().await;
    let id = r.serve(&d, &v1).await;
    t.trash().await;
    d.sweep().await;
    assert_eq!(r.state(id).await, InstanceState::Stopped);
}

/// What a slot names, the sweep tries again, so the hook is done. What no slot names, the hook
/// tries again itself.
async fn a_stop_that_fails_is_tried_again(t: Trash) {
    let r = &t.r;
    let v1 = r.release(None, ReleaseKind::Publish, None).await;
    let id = r.serve(&r.replica(0, None), &v1).await;
    t.trash().await;
    *r.driver.failing_stop.lock().unwrap() = Some(id);
    t.trashed_hook().await.unwrap();
    assert_eq!(r.state(id).await, InstanceState::Running);
    assert_eq!(r.slot_instance(&v1).await, Some(id));
    let other = r.replica(1, None);
    other.sweep().await;
    assert_eq!(r.slot_instance(&v1).await, Some(id));
    *r.driver.failing_stop.lock().unwrap() = None;
    assert_eq!(other.sweep().await, 1);
    assert_eq!(r.state(id).await, InstanceState::Stopped);

    let p = r.row().await;
    let unnamed = r
        .driver
        .start(spec_for(identity_of(&p), Vec::new()))
        .await
        .unwrap()
        .id;
    *r.driver.failing_stop.lock().unwrap() = Some(unnamed);
    assert!(t.trashed_hook().await.is_err());
    *r.driver.failing_stop.lock().unwrap() = None;
    t.trashed_hook().await.unwrap();
    assert_eq!(r.state(unnamed).await, InstanceState::Stopped);
}

/// A runtime that refuses or does not answer: the purge fails in its time, and the slots stay for the
/// next try.
async fn a_purge_waits_until_everything_stopped(t: Trash) {
    let r = &t.r;
    let v1 = r.release(None, ReleaseKind::Publish, None).await;
    let p = r.row().await;
    let d = r.replica(0, None);
    let ids = [r.serve(&d, &v1).await, r.serve(&d, &p).await];
    t.trash().await;
    *r.driver.failing_stop.lock().unwrap() = Some(ids[1]);
    let e = t.purged_hook().await.unwrap_err();
    assert!(
        matches!(&e, Error::Api(a) if a.code == crate::error::ErrorCode::Unavailable),
        "{e}"
    );
    // The one that fails does not hold back the other.
    assert_eq!(r.state(ids[0]).await, InstanceState::Stopped);
    assert_eq!(r.slot_instance(&p).await, Some(ids[1]));
    *r.driver.failing_stop.lock().unwrap() = None;

    r.driver.hanging_stops.store(true, Ordering::SeqCst);
    let begun = std::time::Instant::now();
    let hook = t.hook().with_time(Duration::from_millis(500));
    assert!(hook.app_purged(r.tenant, r.app).await.is_err());
    assert!(begun.elapsed() < Duration::from_secs(5));
    assert_eq!(r.slot_instance(&p).await, Some(ids[1]));
    r.driver.hanging_stops.store(false, Ordering::SeqCst);

    t.purged_hook().await.unwrap();
    assert_eq!(r.state(ids[1]).await, InstanceState::Stopped);
    // A second delivery finds nothing to do.
    t.purged_hook().await.unwrap();
}

/// A start under way makes an instance that nobody can stop yet, so the purge comes again.
async fn a_purge_waits_for_a_start(t: Trash) {
    let r = &t.r;
    let p = r.row().await;
    let first = held_start(&t, &p).await;
    t.trash().await;
    assert!(t.purged_hook().await.is_err());
    r.driver.release.notify_one();
    assert_eq!(first.await.unwrap(), UpstreamAnswer::NotRunning);
    t.purged_hook().await.unwrap();
    assert_eq!(t.running(&p).await, vec![]);
}

/// A request that starts an instance of `row`, held in the driver.
async fn held_start(t: &Trash, row: &DeploymentRow) -> tokio::task::JoinHandle<UpstreamAnswer> {
    t.r.driver.hold_first.store(true, Ordering::SeqCst);
    let (d, q) = (t.r.replica(0, None), preview(row));
    let first = tokio::spawn(async move { d.upstream(&q).await.unwrap() });
    t.r.driver.entered.notified().await;
    first
}

/// The trash comes while the driver starts the instance: the hook finds nothing to stop, and the
/// start stops what it made.
async fn a_start_during_the_trash_stops_itself(t: Trash) {
    let r = &t.r;
    let p = r.row().await;
    let first = held_start(&t, &p).await;
    t.trash().await;
    t.trashed_hook().await.unwrap();
    r.driver.release.notify_one();
    assert_eq!(first.await.unwrap(), UpstreamAnswer::NotRunning);
    assert_eq!(t.running(&p).await, vec![]);
    assert_eq!(r.slot_instance(&p).await, None);
    // The same when a cap comes.
    t.restore().await;
    let first = held_start(&t, &p).await;
    t.cap(|_| true);
    r.driver.release.notify_one();
    assert_eq!(first.await.unwrap(), UpstreamAnswer::NotRunning);
    assert_eq!(t.running(&p).await, vec![]);
}

async fn an_app_in_the_trash_gets_no_token(t: Trash) {
    let r = &t.r;
    let v1 = r.release(None, ReleaseKind::Publish, None).await;
    let p = r.row().await;
    let issuer = crate::apps::workload_tokens::WorkloadTokenIssuer::generate("https://ruum.test");
    let tokens = ServingRunTokens::new(r.gate(1), Arc::new(issuer));
    let (live, preview) = (identity_of(&v1), identity_of(&p));
    let gets = async |id: &WorkloadIdentity| tokens.mint(id).await.unwrap().is_some();
    assert!(gets(&live).await && gets(&preview).await);
    t.trash().await;
    assert!(!gets(&live).await && !gets(&preview).await);
    t.restore().await;
    assert!(gets(&live).await && gets(&preview).await);
    t.cap(|env| env == RecordEnv::Preview);
    assert!(gets(&live).await && !gets(&preview).await);
}

/// The hook comes after the restore: what a visit started since then goes on.
async fn a_late_trash_hook_leaves_a_restored_app_alone(t: Trash) {
    let r = &t.r;
    let p = r.row().await;
    let id = r.serve(&r.replica(0, None), &p).await;
    t.trashed_hook().await.unwrap();
    assert_eq!(r.state(id).await, InstanceState::Running);
}

async fn the_cap_of_the_previews_stops_the_previews_only(t: Trash) {
    let r = &t.r;
    let d = r.replica(0, None);
    let v1 = r.release(None, ReleaseKind::Publish, None).await;
    let p = r.row().await;
    let (v, prev) = (r.serve(&d, &v1).await, r.serve(&d, &p).await);
    t.cap(|env| env == RecordEnv::Preview);
    assert_eq!(
        d.upstream(&preview(&p)).await.unwrap(),
        UpstreamAnswer::OverLimit
    );
    assert!(!d.active(&preview(&p)).await.unwrap());
    assert_eq!(d.upstream(&live(&v1)).await.unwrap(), ready_url(v));
    assert_eq!(d.sweep().await, 1);
    assert_eq!(r.state(prev).await, InstanceState::Stopped);
    assert_eq!(r.state(v).await, InstanceState::Running);
    t.uncap();
    r.serve(&d, &p).await;
}

/// The cap belongs to the space: it needs no live deployment, and a restore does not go around it.
async fn a_cap_stops_a_restored_app_and_one_with_only_previews(t: Trash) {
    let r = &t.r;
    let d = r.replica(0, None);
    let p = r.row().await;
    let id = r.serve(&d, &p).await;
    t.trash().await;
    t.trashed_hook().await.unwrap();
    assert_eq!(r.state(id).await, InstanceState::Stopped);
    t.cap(|_| true);
    // The trash comes first.
    assert_eq!(
        d.upstream(&preview(&p)).await.unwrap(),
        UpstreamAnswer::NotRunning
    );
    t.restore().await;
    let starts = r.starts();
    assert_eq!(
        d.upstream(&preview(&p)).await.unwrap(),
        UpstreamAnswer::OverLimit
    );
    assert_eq!(r.starts(), starts);
    t.uncap();
    r.serve(&d, &p).await;
}

/// The store goes away under a directory: the running instance goes on for a while, and nothing
/// starts. A cap still counts. `fail` breaks the store of `d` only.
async fn a_blink_of_the_store(t: &Trash, d: &SandboxDirectory, fail: impl AsyncFnOnce()) {
    let r = &t.r;
    let (runs, sleeps) = (r.row().await, r.row().await);
    let id = r.serve(d, &runs).await;
    fail().await;
    let starts = r.starts();
    for _ in 0..3 {
        assert_eq!(d.upstream(&preview(&runs)).await.unwrap(), ready_url(id));
    }
    assert!(d.upstream(&preview(&sleeps)).await.is_err());
    // The record is of this app only.
    let mut other = preview(&runs);
    other.app_id = NodeId::new();
    assert!(d.upstream(&other).await.is_err());
    assert_eq!(d.sweep().await, 0);
    assert_eq!(r.state(id).await, InstanceState::Running);
    t.cap(|_| true);
    assert_eq!(
        d.upstream(&preview(&runs)).await.unwrap(),
        UpstreamAnswer::OverLimit
    );
    t.uncap();
    // It does not start or wake an instance.
    r.driver.stop(r.tenant, id).await.unwrap();
    assert!(d.upstream(&preview(&runs)).await.is_err());
    assert_eq!(r.starts(), starts);
}

#[tokio::test]
async fn a_running_app_outlives_a_blink_of_the_memory_store() {
    let store = Arc::new(MemoryAppStore::new(None));
    let (tenant, u, n) = (TenantId::new(), UserId::new(), NodeId::new());
    let trash = store.clone();
    let t = Trash {
        r: Replicas::new(vec![store.clone()], tenant, u, n).await,
        set: Box::new(move |on| {
            trash.faults.trashed.store(on, Ordering::SeqCst);
            Box::pin(std::future::ready(()))
        }),
    };
    let faulty = |on| store.faults.sandbox_reads.store(on, Ordering::SeqCst);
    let d = t.r.replica(0, None);
    a_blink_of_the_store(&t, &d, async || faulty(true)).await;

    // Not for longer than the time.
    faulty(false);
    let row = t.r.row().await;
    let id = t.r.serve(&d, &row).await;
    faulty(true);
    assert_eq!(d.upstream(&preview(&row)).await.unwrap(), ready_url(id));
    tokio::time::pause();
    tokio::time::advance(KNOWN_FOR + Duration::from_secs(1)).await;
    tokio::time::resume();
    assert!(d.upstream(&preview(&row)).await.is_err());

    // A "no" ends what was known.
    faulty(false);
    assert_eq!(d.upstream(&preview(&row)).await.unwrap(), ready_url(id));
    t.trash().await;
    assert_eq!(
        d.upstream(&preview(&row)).await.unwrap(),
        UpstreamAnswer::NotRunning
    );
    faulty(true);
    assert!(d.upstream(&preview(&row)).await.is_err());
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_running_app_outlives_a_blink_of_the_database(pool: sqlx::PgPool) {
    let own = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    let mut t = in_postgres(pool).await;
    t.r.stores.push(Arc::new(PgAppStore::new(own.clone())));
    let d = t.r.replica(2, None);
    a_blink_of_the_store(&t, &d, async || own.close().await).await;
}

/// The cost: a warm request reads the app, the deployment and the standing of the app, once each. So
/// does a token renewal. While the store does not answer, a token is an error and no refusal.
#[tokio::test]
async fn what_a_warm_request_and_a_renewal_read() {
    let store = Arc::new(MemoryAppStore::new(None));
    let (tenant, u, n) = (TenantId::new(), UserId::new(), NodeId::new());
    let r = Replicas::new(vec![store.clone()], tenant, u, n).await;
    let d = r.replica(0, None);
    let row = r.row().await;
    r.serve(&d, &row).await;
    store.faults.reads.store(0, Ordering::SeqCst);
    r.serve(&d, &row).await;
    assert_eq!(store.faults.reads.swap(0, Ordering::SeqCst), 3);
    let issuer = crate::apps::workload_tokens::WorkloadTokenIssuer::generate("https://ruum.test");
    let tokens = ServingRunTokens::new(r.gate(0), Arc::new(issuer));
    assert!(tokens.mint(&identity_of(&row)).await.unwrap().is_some());
    assert_eq!(store.faults.reads.swap(0, Ordering::SeqCst), 3);
    store.faults.sandbox_reads.store(true, Ordering::SeqCst);
    assert!(tokens.mint(&identity_of(&row)).await.is_err());
}

/// The Postgres store reads the trash and the state of the node; an app that is not there counts as
/// trashed, also one of another space.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_says_how_an_app_stands(pool: sqlx::PgPool) {
    let t = in_postgres(pool.clone()).await;
    let (store, tenant, app) = (&t.r.stores[1], t.r.tenant, t.r.app);
    let s = store.standing(tenant, app).await.unwrap();
    assert!(!s.trashed && s.state.is_some(), "{s:?}");
    let mut tx = pool.begin().await.unwrap();
    for sql in [
        "set local ruum.system = 'on'",
        "update typed_nodes set state = 'suspended', state_reason = 'over_limit'",
    ] {
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
    let s = store.standing(tenant, app).await.unwrap();
    assert_eq!(
        s.state,
        Some((ProviderState::Suspended, Some("over_limit".into())))
    );
    let gate = t.r.gate(1);
    let ask = gate.ask(tenant, app, RecordEnv::Live).await.unwrap();
    assert_eq!(ask, Err(Refusal::OverLimit));
    t.trash().await;
    assert!(store.standing(tenant, app).await.unwrap().trashed);
    t.restore().await;
    for (tenant, app) in [(tenant, NodeId::new()), (TenantId::new(), app)] {
        assert!(store.standing(tenant, app).await.unwrap().trashed);
    }
}

/// The real tree: an app in a folder of a folder that goes to the trash is in the trash too. It
/// starts at the next visit after the restore, also before the hook of the restore has run. Without
/// the hook of the trash nothing serves either.
#[tokio::test]
async fn an_app_below_a_trashed_folder_does_not_run() {
    use crate::nodes::{NewNode, NodeKind};
    let w = world().await;
    let (a, owner) = w.tenant_app("folders").await;
    let ctx = Context {
        tenant: a.tenant,
        actor: Actor::user(owner),
        scope: None,
        idempotency_key: None,
    };
    let mut parent = w.s.nodes.get(&ctx, a.app).await.unwrap().parent_id.unwrap();
    let mut folders = Vec::new();
    for name in ["outer", "inner"] {
        let new = NewNode {
            parent_id: parent,
            name: name.into(),
            kind: NodeKind::Folder,
            node_type: None,
            link: None,
            on_conflict: OnConflict::Fail,
        };
        parent = w.s.nodes.create(&ctx, new).await.unwrap().value.id;
        folders.push(parent);
    }
    let app =
        w.s.apps
            .create(
                &ctx,
                crate::apps::CreateApp {
                    reuse_retired_address: false,
                    parent_id: parent,
                    name: "below".into(),
                    settings: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
    let below = Seeded {
        tenant: a.tenant,
        app,
    };
    let row = w
        .deployment(
            &below,
            owner,
            RecordEnv::Preview,
            DeploymentState::Ready,
            "node22",
        )
        .await;
    let d = w.directory(Some(counting_spec(Arc::default())));
    let q = preview(&row);
    let ready = |a| matches!(a, UpstreamAnswer::Ready { .. });
    assert!(ready(d.upstream(&q).await.unwrap()));
    let id = d.instance_of(&q).unwrap();
    w.s.nodes.trash(&ctx, folders[0], None).await.unwrap();
    assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::NotRunning);
    assert_eq!(d.sweep().await, 1);
    assert_eq!(
        w.driver.status(a.tenant, id).await.unwrap().state,
        InstanceState::Stopped
    );
    let gate = w.s.run_gate();
    assert!(gate.in_trash(a.tenant, app).await.unwrap());
    // The hook of the trash ran, and the one of the restore did not.
    w.s.nodes
        .restore(&ctx, folders[0], Default::default())
        .await
        .unwrap();
    suspended(&w, a.tenant, app, Some("trashed")).await;
    assert!(ready(d.upstream(&q).await.unwrap()));
    suspended(&w, a.tenant, app, None).await;
    assert_eq!(d.upstream(&q).await.unwrap(), UpstreamAnswer::NotRunning);
}

async fn suspended(w: &World, tenant: TenantId, app: NodeId, reason: Option<&str>) {
    let typed = &w.s.typed_nodes;
    let row = typed.get(tenant, app).await.unwrap().unwrap();
    let status = crate::providers::ProviderStatus {
        node_id: app,
        state: ProviderState::Suspended,
        generation: row.generation + 1,
        observed_version_id: None,
        reason: reason.map(str::to_string),
        message: None,
        detail: None,
        export: None,
        at: crate::now(),
    };
    typed.report(tenant, &status).await.unwrap();
    let row = typed.get(tenant, app).await.unwrap().unwrap();
    assert_eq!((row.state, row.reason.as_deref()), (status.state, reason));
}

/// The instance of a start before a release, which has no deployment row, and the ID of the release.
async fn release_start(t: &Trash, left: time::Duration) -> (InstanceId, WorkloadIdentity) {
    let r = &t.r;
    let identity = WorkloadIdentity {
        tenant: r.tenant,
        app: r.app,
        deployment: uuid::Uuid::now_v7(),
        environment: crate::runtime::Environment::Live,
    };
    let spec = spec_for(identity, Vec::new());
    r.registry.push(&identity, &digest());
    r.stores[0]
        .open_release_start(r.tenant, r.app, identity.deployment, crate::now() + left)
        .await
        .unwrap();
    (r.driver.start(spec).await.unwrap().id, identity)
}

/// Card PROVSAFE: the trash, its sweep and the purge find the instance of a start before a release,
/// whose deployment has no row yet.
async fn a_start_before_a_release_stops_with_its_app(t: Trash) {
    let r = &t.r;
    let minutes = time::Duration::minutes(10);
    let (id, _) = release_start(&t, minutes).await;
    let other = r.replica(1, None);
    other.sweep().await;
    assert_eq!(
        r.state(id).await,
        InstanceState::Running,
        "a start under way"
    );
    t.trash().await;
    t.trashed_hook().await.unwrap();
    assert_eq!(r.state(id).await, InstanceState::Stopped);

    // The hook did not run, or this one started after it: the sweep.
    let (id, identity) = release_start(&t, minutes).await;
    assert_eq!(other.sweep().await, 1);
    assert_eq!(r.state(id).await, InstanceState::Stopped);

    // The purge waits until the start has ended, also when nothing of it runs now.
    assert!(t.purged_hook().await.is_err());
    r.stores[0]
        .end_release_start(r.tenant, identity.deployment)
        .await
        .unwrap();
    assert!(t.purged_hook().await.is_err(), "the first start is open");
    let open = r.stores[0].app_sandboxes(r.tenant, r.app).await.unwrap();
    for s in open.iter().filter(|s| s.release_start) {
        r.stores[0]
            .end_release_start(r.tenant, s.deployment_id)
            .await
            .unwrap();
    }
    t.purged_hook().await.unwrap();
}

/// Card PROVSAFE: the release writes its deployment while the sweep looks at the start before it:
/// what runs of it now serves, and goes on.
async fn the_sweep_leaves_a_release_that_was_written_meanwhile(t: Trash) {
    let r = &t.r;
    let (id, identity) = release_start(&t, -time::Duration::hours(1)).await;
    let (store, user) = (r.stores[0].clone(), r.user);
    *r.driver.before_list.lock().unwrap() = Some(Box::pin(async move {
        let ctx = Context {
            tenant: identity.tenant,
            actor: Actor::user(user),
            scope: None,
            idempotency_key: None,
        };
        let live = (RecordEnv::Live, DeploymentState::Live);
        let mut d = crate::apps::store::conformance::deployment(identity.app, live.0, live.1);
        d.id = identity.deployment;
        store.insert_deployment(&ctx, d).await.unwrap();
    }));
    assert_eq!(r.replica(1, None).sweep().await, 0);
    assert!(r.driver.before_list.lock().unwrap().is_none());
    assert_eq!(r.state(id).await, InstanceState::Running);
}

/// Card PROVSAFE: the server that started an instance before a release is gone. Its record ran out:
/// the sweep of another server stops the instance and then ends the record, not before. While a start
/// may still be under way, the record stays.
async fn the_sweep_ends_what_a_lost_start_before_a_release_left(t: Trash) {
    let r = &t.r;
    let (id, identity) = release_start(&t, -time::Duration::seconds(1)).await;
    let other = r.replica(1, None);
    assert_eq!(other.sweep().await, 1);
    assert_eq!(r.state(id).await, InstanceState::Stopped);
    other.sweep().await;
    let open = r.stores[0].app_sandboxes(r.tenant, r.app).await.unwrap();
    assert!(open.iter().any(|s| s.deployment_id == identity.deployment));
    r.stores[0]
        .end_release_start(r.tenant, identity.deployment)
        .await
        .unwrap();

    let (id, identity) = release_start(&t, -time::Duration::hours(1)).await;
    let strays = async || {
        r.stores[0]
            .stray_release_starts(None, crate::now(), 100)
            .await
            .unwrap()
            .len()
    };
    *r.driver.failing_stop.lock().unwrap() = Some(id);
    other.sweep().await;
    assert_eq!(
        (r.state(id).await, strays().await),
        (InstanceState::Running, 1)
    );
    *r.driver.failing_stop.lock().unwrap() = None;
    assert_eq!(other.sweep().await, 1);
    assert_eq!(
        (r.state(id).await, strays().await),
        (InstanceState::Stopped, 0)
    );
    assert_eq!(r.driver.instances_of(&identity).await.unwrap(), vec![]);
}

/// Card PROVSAFE: sessions, logins and partner keys ask the whole rule; only a usage cap does not
/// turn the visitor away.
async fn a_gate_admits_what_the_rule_admits(t: Trash) {
    let r = &t.r;
    let admits = async || r.gate(1).admits(r.tenant, r.app).await.unwrap();
    assert!(admits().await);
    t.cap(|_| true);
    assert!(admits().await);
    t.trash().await;
    assert!(!admits().await);
}
