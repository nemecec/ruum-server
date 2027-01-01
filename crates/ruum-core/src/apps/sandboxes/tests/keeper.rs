//! Always-on apps (card LR-5a): [`crate::apps::keeper`] with the directory, on the memory store and on
//! Postgres. The instances get the spec of a node22 app, so its idle timer is the real one.

use super::trash::{Trash, in_memory, in_postgres};
use super::*;
use crate::apps::deployments::node22::{Node22Settings, workload_spec};
use crate::apps::keeper::{Keeper, KeeperSettings, PlanAllows};
use crate::apps::plan::AppPlanLimits;
use crate::tenants::Plan;
use std::sync::atomic::AtomicBool;

/// The idle time of the instances in these tests.
const IDLE: Duration = Duration::from_millis(1200);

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

on_both!(
    an_app_without_visitors_runs_on_and_sleeps_without_the_keeper,
    it_starts_after_a_publish_a_lost_pod_and_a_new_server,
    two_servers_make_one_instance,
    an_app_in_the_trash_or_over_a_cap_is_left_alone,
    the_trash_wins_over_a_start_under_way,
    only_the_live_version_is_kept,
    a_full_workspace_is_tried_again,
    a_preview_does_not_take_the_place_of_an_app_that_is_down,
);

fn manifest(min_instances: u32) -> Value {
    serde_json::json!({ "runtime": "node22", "start": "x",
        "resources": { "min_instances": min_instances } })
}

/// The spec of the product for `row`, with `command` as the program of the memory driver.
fn node22(command: &'static [&'static str]) -> SpecMaker {
    Arc::new(move |row: DeploymentRow| {
        let mut spec = workload_spec(
            identity_of(&row),
            row.manifest.as_ref().unwrap(),
            Some(digest().as_str()),
            &AppPlanLimits::of(Plan::Team),
            &Node22Settings {
                idle_timeout: IDLE,
                ..Node22Settings::default()
            },
            SecretValue::new("keeper-token"),
            Vec::new(),
        )
        .unwrap();
        spec.command = command.iter().map(|s| (*s).to_owned()).collect();
        if let WorkloadKind::Service(s) = &mut spec.kind {
            let health = s.health.as_mut().unwrap();
            (health.interval, health.failure_threshold) = (Duration::from_millis(10), 1);
        }
        Box::pin(async move { Some(spec) })
    })
}

fn settings() -> KeeperSettings {
    KeeperSettings {
        touch_every: IDLE / 6,
        unhealthy_for: Duration::from_millis(400),
        turn: Duration::from_secs(20),
        ..KeeperSettings::for_idle(IDLE)
    }
}

fn plan(allows: bool) -> (Arc<AtomicBool>, PlanAllows) {
    let flag = Arc::new(AtomicBool::new(allows));
    let read = flag.clone();
    let plan: PlanAllows = Arc::new(move |_| {
        let allows = read.load(Ordering::SeqCst);
        Box::pin(async move { Ok(allows) })
    });
    (flag, plan)
}

/// The keeper of server `n`, which knows no instance yet.
fn keeper(t: &Trash, n: usize) -> (Keeper, SandboxDirectory) {
    let d = t.r.replica_of(n, node22(&[]));
    (
        Keeper::new(d.clone(), plan(true).1, settings(), Default::default()),
        d,
    )
}

/// Rounds of `keepers` for `time`.
async fn rounds(keepers: &[&Keeper], time: Duration) {
    let begun = tokio::time::Instant::now();
    while begun.elapsed() < time {
        futures::future::join_all(keepers.iter().map(|k| k.round())).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Rounds until an instance of `row` runs that is not `other`.
async fn runs(t: &Trash, k: &Keeper, row: &DeploymentRow, other: Option<InstanceId>) -> InstanceId {
    let begun = tokio::time::Instant::now();
    loop {
        k.round().await;
        if let Some(id) = t.r.slot_instance(row).await
            && Some(id) != other
            && t.r.state(id).await == InstanceState::Running
        {
            return id;
        }
        assert!(begun.elapsed() < Duration::from_secs(20), "it never ran");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Waits until `id` scaled to zero, which only its idle timer does.
async fn sleeps(r: &Replicas, id: InstanceId) {
    let begun = tokio::time::Instant::now();
    while r.state(id).await != InstanceState::ScaledToZero {
        assert!(begun.elapsed() < Duration::from_secs(20), "it never slept");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

impl Replicas {
    /// A live release of `app` with `manifest`.
    async fn release_of(
        &self,
        app: NodeId,
        expected_live: Option<Uuid>,
        kind: ReleaseKind,
        manifest: Value,
    ) -> DeploymentRow {
        self.release_in(self.tenant, app, expected_live, kind, manifest)
            .await
    }

    async fn release_in(
        &self,
        tenant: TenantId,
        app: NodeId,
        expected_live: Option<Uuid>,
        kind: ReleaseKind,
        manifest: Value,
    ) -> DeploymentRow {
        let mut d = crate::apps::store::conformance::deployment(
            app,
            RecordEnv::Live,
            DeploymentState::Live,
        );
        d.manifest = Some(manifest);
        let rollback_of = (kind == ReleaseKind::Rollback)
            .then_some(expected_live)
            .flatten();
        let row = self.stores[0]
            .release(
                &crate::apps::store::conformance::ctx(tenant, self.user),
                d,
                Release {
                    kind,
                    expected_live,
                    restored_from: None,
                    rollback_of,
                    approval_id: None,
                    migrations_applied: 0,
                    rollback: None,
                },
            )
            .await
            .unwrap()
            .deployment;
        self.registry.push(&identity_of(&row), &digest());
        row
    }

    async fn always_on(&self, expected_live: Option<Uuid>) -> DeploymentRow {
        self.release_of(self.app, expected_live, ReleaseKind::Publish, manifest(1))
            .await
    }

    async fn add_app(&self, tenant: TenantId, app: NodeId) {
        use crate::apps::store::conformance;
        let slug = format!("kept-{}", &Uuid::now_v7().simple().to_string()[20..]);
        self.stores[0]
            .insert_app(
                &conformance::ctx(tenant, self.user),
                conformance::app(app, &slug),
            )
            .await
            .unwrap()
            .unwrap();
    }
}

/// Three idle times without a request. Then nobody keeps it, and its idle timer ends it.
async fn an_app_without_visitors_runs_on_and_sleeps_without_the_keeper(t: Trash) {
    let row = t.r.always_on(None).await;
    let (k, d) = keeper(&t, 0);
    let id = runs(&t, &k, &row, None).await;
    rounds(&[&k], IDLE * 3).await;
    assert_eq!(t.r.state(id).await, InstanceState::Running);
    assert_eq!(t.r.starts(), 1);
    assert_eq!(t.r.driver.wakes.load(Ordering::SeqCst), 0);

    sleeps(&t.r, id).await;
    // The keeper is back: it wakes the same instance, and the count says so.
    assert_eq!(runs(&t, &k, &row, None).await, id);
    let counted = AlwaysOnRuns {
        starts: 1,
        wakes: 1,
    };
    assert_eq!(d.always_on_runs(), counted);
}

async fn it_starts_after_a_publish_a_lost_pod_and_a_new_server(t: Trash) {
    let r = &t.r;
    let v1 = r.always_on(None).await;
    let (k, _) = keeper(&t, 0);
    let first = runs(&t, &k, &v1, None).await;
    let v2 = r.always_on(Some(v1.id)).await;
    let second = runs(&t, &k, &v2, None).await;
    assert_ne!(first, second);
    // Behind the back of the server.
    r.driver.stop(r.tenant, second).await.unwrap();
    let third = runs(&t, &k, &v2, Some(second)).await;
    // Another server finds the instance that runs, and keeps it.
    drop(k);
    let (k, _) = keeper(&t, 1);
    rounds(&[&k], IDLE * 2).await;
    assert_eq!(r.state(third).await, InstanceState::Running);
    assert_eq!(r.starts(), 3);
    // It ends while no server runs.
    drop(k);
    r.driver.stop(r.tenant, third).await.unwrap();
    runs(&t, &keeper(&t, 0).0, &v2, Some(third)).await;
    assert_eq!(r.starts(), 4);
}

async fn two_servers_make_one_instance(t: Trash) {
    let row = t.r.always_on(None).await;
    let (one, two) = (keeper(&t, 0).0, keeper(&t, 1).0);
    rounds(&[&one, &two], IDLE).await;
    let id = runs(&t, &one, &row, None).await;
    assert_eq!(t.r.starts(), 1);
    // It ends: the two start one new instance.
    t.r.driver.stop(t.r.tenant, id).await.unwrap();
    rounds(&[&one, &two], IDLE).await;
    runs(&t, &two, &row, Some(id)).await;
    assert_eq!(t.r.starts(), 2);
    assert_eq!(t.running(&row).await.len(), 1);
}

async fn an_app_in_the_trash_or_over_a_cap_is_left_alone(t: Trash) {
    let r = &t.r;
    let row = r.always_on(None).await;
    let (k, d) = keeper(&t, 0);
    let first = runs(&t, &k, &row, None).await;
    t.trash().await;
    // No hook yet: the keeper no longer touches it.
    rounds(&[&k], IDLE * 2).await;
    assert_eq!(r.state(first).await, InstanceState::ScaledToZero);
    t.trashed_hook().await.unwrap();
    rounds(&[&k], IDLE / 4).await;
    assert_eq!((r.starts(), t.running(&row).await), (1, vec![]));

    t.restore().await;
    let second = runs(&t, &k, &row, Some(first)).await;
    t.cap(|_| true);
    d.sweep().await;
    rounds(&[&k], IDLE / 4).await;
    assert_eq!(r.state(second).await, InstanceState::Stopped);
    assert_eq!(r.starts(), 2);
    t.uncap();
    runs(&t, &k, &row, Some(second)).await;
}

/// The app goes to the trash while the driver makes the instance that the keeper asked for.
async fn the_trash_wins_over_a_start_under_way(t: Trash) {
    let r = &t.r;
    let row = r.always_on(None).await;
    let (k, _) = keeper(&t, 0);
    r.driver.hold_first.store(true, Ordering::SeqCst);
    k.round().await;
    r.driver.entered.notified().await;
    t.trash().await;
    t.trashed_hook().await.unwrap();
    // A purge waits for the start.
    assert!(t.purged_hook().await.is_err());
    r.driver.release.notify_one();
    let begun = tokio::time::Instant::now();
    while t.purged_hook().await.is_err() {
        assert!(begun.elapsed() < Duration::from_secs(20));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    rounds(&[&k], IDLE / 4).await;
    assert_eq!((r.starts(), t.running(&row).await), (1, vec![]));
}

/// A version that a release replaced sleeps after its idle time, and a preview that asks for the same is
/// never started. A rollback to a version that does not ask ends the keeping.
async fn only_the_live_version_is_kept(t: Trash) {
    let r = &t.r;
    let mut preview = crate::apps::store::conformance::deployment(
        r.app,
        RecordEnv::Preview,
        DeploymentState::Ready,
    );
    preview.manifest = Some(manifest(1));
    let ctx = crate::apps::store::conformance::ctx(r.tenant, r.user);
    let preview = r.stores[0].insert_deployment(&ctx, preview).await.unwrap();
    let v1 = r.always_on(None).await;
    let (k, _) = keeper(&t, 0);
    let old = runs(&t, &k, &v1, None).await;
    let v2 = r.always_on(Some(v1.id)).await;
    let new = runs(&t, &k, &v2, None).await;
    rounds(&[&k], IDLE * 2).await;
    assert_eq!(r.state(old).await, InstanceState::ScaledToZero);
    assert_eq!(r.state(new).await, InstanceState::Running);
    let v3 = r
        .release_of(r.app, Some(v2.id), ReleaseKind::Rollback, manifest(0))
        .await;
    rounds(&[&k], IDLE * 2).await;
    assert_eq!(r.state(new).await, InstanceState::ScaledToZero);
    for row in [&preview, &v3] {
        assert_eq!(t.running(row).await, vec![]);
    }
    assert_eq!(r.starts(), 2);
}

/// The place is taken: nothing starts, and the first round after it is free starts the app.
async fn a_full_workspace_is_tried_again(t: Trash) {
    let r = &t.r;
    let limit = SandboxLimit::new(1, IDLE);
    let d = r.replica_of(0, node22(&[])).with_limit(limit);
    let (row, p) = (r.always_on(None).await, r.row().await);
    let taken = r.serve(&d, &p).await;
    let k = Keeper::new(d.clone(), plan(true).1, settings(), Default::default());
    rounds(&[&k], IDLE / 4).await;
    assert_eq!((r.starts(), t.running(&row).await), (1, vec![]));
    r.driver.stop(r.tenant, taken).await.unwrap();
    d.sweep().await;
    // The answer "full" holds for 3 s in this process.
    runs(&t, &k, &row, None).await;
}

/// Card LR-5b: the app is down, and a preview waits for a place. The place of the app stays its own.
async fn a_preview_does_not_take_the_place_of_an_app_that_is_down(t: Trash) {
    let r = &t.r;
    for s in &r.stores {
        s.set_always_on(Some(plan(true).1));
    }
    let d = r
        .replica_of(0, node22(&[]))
        .with_limit(SandboxLimit::new(1, IDLE));
    let (row, p) = (r.always_on(None).await, r.row().await);
    let k = Keeper::new(d.clone(), plan(true).1, settings(), Default::default());
    let first = runs(&t, &k, &row, None).await;
    r.driver.stop(r.tenant, first).await.unwrap();
    d.sweep().await;
    let asked = query(&p, AppEnv::Preview);
    assert_eq!(d.upstream(&asked).await.unwrap(), UpstreamAnswer::OverLimit);
    runs(&t, &k, &row, Some(first)).await;
    assert_eq!(t.running(&p).await, vec![]);
}

/// Postgres only: the trash of the memory store is one for all apps.
#[sqlx::test(migrations = "../../migrations")]
async fn only_the_first_app_of_a_workspace_is_kept(pool: sqlx::PgPool) {
    use crate::apps::store::conformance::tests::pg_app_node;
    let t = in_postgres(pool.clone()).await;
    let r = &t.r;
    let second = pg_app_node(&pool, r.tenant, r.user).await;
    r.add_app(r.tenant, second).await;
    // The second app went live first: the age of the app counts.
    let b1 = r
        .release_of(second, None, ReleaseKind::Publish, manifest(1))
        .await;
    let a = r.always_on(None).await;
    let (allows, plan) = plan(true);
    let k = Keeper::new(
        r.replica_of(0, node22(&[])),
        plan,
        settings(),
        Default::default(),
    );
    let ida = runs(&t, &k, &a, None).await;
    rounds(&[&k], IDLE / 4).await;
    assert_eq!((r.starts(), t.running(&b1).await), (1, vec![]));

    // The first one is in the trash: the place is free. After its restore it is the first one again.
    t.trash().await;
    t.trashed_hook().await.unwrap();
    let idb = runs(&t, &k, &b1, None).await;
    t.restore().await;
    let ida = runs(&t, &k, &a, Some(ida)).await;
    rounds(&[&k], IDLE * 2).await;
    assert_eq!(r.state(idb).await, InstanceState::ScaledToZero);
    assert_eq!(r.state(ida).await, InstanceState::Running);

    // A rollback of the second app to a version that asks for the same changes nothing.
    let b2 = r
        .release_of(second, Some(b1.id), ReleaseKind::Rollback, manifest(1))
        .await;
    rounds(&[&k], IDLE / 4).await;
    assert_eq!((r.starts(), t.running(&b2).await), (3, vec![]));

    // A smaller plan keeps none.
    allows.store(false, Ordering::SeqCst);
    rounds(&[&k], IDLE * 2).await;
    assert_eq!(r.state(ida).await, InstanceState::ScaledToZero);
    assert_eq!(r.starts(), 3);
}

/// Eight workspaces with one app each. The starts wait at the maker of the spec.
struct Eight {
    t: Trash,
    rows: Vec<DeploymentRow>,
    /// Starts that run now, and the most that ran together.
    running: Arc<(AtomicUsize, AtomicUsize)>,
    /// Each permit lets one start go on.
    go: Arc<tokio::sync::Semaphore>,
    directory: SandboxDirectory,
}

async fn eight() -> Eight {
    let t = in_memory().await;
    let mut rows = vec![t.r.always_on(None).await];
    for _ in 1..8 {
        let (tenant, app) = (TenantId::new(), NodeId::new());
        t.r.add_app(tenant, app).await;
        let row =
            t.r.release_in(tenant, app, None, ReleaseKind::Publish, manifest(1))
                .await;
        rows.push(row);
    }
    let running: Arc<(AtomicUsize, AtomicUsize)> = Arc::default();
    let go = Arc::new(tokio::sync::Semaphore::new(0));
    let (count, wait, inner) = (running.clone(), go.clone(), node22(&[]));
    let spec: SpecMaker = Arc::new(move |row| {
        let (count, wait, spec) = (count.clone(), wait.clone(), inner(row));
        Box::pin(async move {
            let n = count.0.fetch_add(1, Ordering::SeqCst) + 1;
            count.1.fetch_max(n, Ordering::SeqCst);
            wait.acquire().await.unwrap().forget();
            count.0.fetch_sub(1, Ordering::SeqCst);
            spec.await
        })
    });
    let directory = t.r.replica_of(0, spec);
    Eight {
        t,
        rows,
        running,
        go,
        directory,
    }
}

#[tokio::test]
async fn at_most_five_start_at_a_time() {
    let e = eight().await;
    let k = Keeper::new(
        e.directory.clone(),
        plan(true).1,
        settings(),
        Default::default(),
    );
    rounds(&[&k], Duration::from_millis(300)).await;
    assert_eq!(e.running.0.load(Ordering::SeqCst), 5);
    e.go.add_permits(100);
    let begun = tokio::time::Instant::now();
    while e.directory.always_on_runs().starts < 8 {
        assert!(begun.elapsed() < Duration::from_secs(20));
        k.round().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(e.running.1.load(Ordering::SeqCst), 5);
    for row in &e.rows {
        assert_eq!(e.t.running(row).await.len(), 1);
    }
    assert_eq!(e.t.r.starts(), 8);
}

/// The server stops while three apps wait for their turn: they do not start, and the keeper ends.
#[tokio::test]
async fn no_app_starts_after_the_stop() {
    let e = eight().await;
    let of_server = crate::apps::deployments::runs::Rounds::default();
    let k = Keeper::new(
        e.directory.clone(),
        plan(true).1,
        settings(),
        of_server.clone(),
    );
    rounds(&[&k], Duration::from_millis(300)).await;
    assert_eq!(e.running.0.load(Ordering::SeqCst), 5);
    of_server.stop();
    e.go.add_permits(100);
    tokio::time::timeout(Duration::from_secs(5), k.run())
        .await
        .expect("the keeper ends");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(e.t.r.starts(), 5);
}

/// A start that goes on after its turn (card LR-5b) still counts as work of the server: the stop waits
/// for its end.
#[tokio::test]
async fn the_stop_waits_for_a_start_that_outlived_its_turn() {
    let e = eight().await;
    let of_server = crate::apps::deployments::runs::Rounds::default();
    let turns = KeeperSettings {
        turn: Duration::from_millis(50),
        ..settings()
    };
    let k = Keeper::new(e.directory.clone(), plan(true).1, turns, of_server.clone());
    let begun = tokio::time::Instant::now();
    while e.running.0.load(Ordering::SeqCst) < 8 {
        assert!(begun.elapsed() < Duration::from_secs(20));
        k.round().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Every turn is over, and every start still runs.
    tokio::time::sleep(Duration::from_millis(200)).await;
    of_server.stop();
    let early = tokio::time::timeout(Duration::from_millis(300), of_server.idle()).await;
    assert!(early.is_err(), "the starts still run");
    e.go.add_permits(100);
    tokio::time::timeout(Duration::from_secs(10), of_server.idle())
        .await
        .expect("the starts ended");
    assert_eq!(e.t.r.starts(), 8);
}

/// Card LR-5b: five starts take long. Their turns end, so the other apps start, and none starts twice.
#[tokio::test]
async fn slow_starts_do_not_hold_the_turns_of_others() {
    let e = eight().await;
    let turns = KeeperSettings {
        turn: Duration::from_millis(400),
        ..settings()
    };
    let k = Keeper::new(e.directory.clone(), plan(true).1, turns, Default::default());
    rounds(&[&k], Duration::from_millis(200)).await;
    assert_eq!(e.running.0.load(Ordering::SeqCst), 5);
    let begun = tokio::time::Instant::now();
    while e.running.0.load(Ordering::SeqCst) < 8 {
        assert!(begun.elapsed() < Duration::from_secs(20));
        k.round().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    e.go.add_permits(100);
    while e.directory.always_on_runs().starts < 8 {
        assert!(begun.elapsed() < Duration::from_secs(20));
        k.round().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    rounds(&[&k], Duration::from_millis(200)).await;
    assert_eq!(e.t.r.starts(), 8);
}

/// Card ALWAYSON2: starts that lost their turn still hold a place. With six of them nothing more begins,
/// and the others begin when those end.
#[tokio::test]
async fn slow_starts_are_bounded_also_without_a_turn() {
    let e = eight().await;
    let places = KeeperSettings {
        turn: Duration::from_millis(50),
        together: 6,
        ..settings()
    };
    let k = Keeper::new(
        e.directory.clone(),
        plan(true).1,
        places,
        Default::default(),
    );
    rounds(&[&k], Duration::from_millis(900)).await;
    assert_eq!(e.running.0.load(Ordering::SeqCst), 6);
    // One ends, and one begins.
    e.go.add_permits(1);
    rounds(&[&k], Duration::from_millis(500)).await;
    assert_eq!(e.running.0.load(Ordering::SeqCst), 6);
    assert_eq!(e.t.r.starts(), 1);
    e.go.add_permits(100);
    let begun = tokio::time::Instant::now();
    while e.directory.always_on_runs().starts < 8 {
        assert!(begun.elapsed() < Duration::from_secs(20));
        k.round().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(e.running.1.load(Ordering::SeqCst), 6);
    assert_eq!(e.t.r.starts(), 8);
}

/// Card ALWAYSON2: the older app rolled back to an always-on version while the newer one had the place. The
/// keeper keeps the newer one, as the store counts.
#[sqlx::test(migrations = "../../migrations")]
async fn the_keeper_keeps_the_app_that_has_the_place(pool: sqlx::PgPool) {
    use crate::apps::store::conformance::tests::pg_app_node;
    let t = in_postgres(pool.clone()).await;
    let r = &t.r;
    for s in &r.stores {
        s.set_always_on(Some(plan(true).1));
    }
    let second = pg_app_node(&pool, r.tenant, r.user).await;
    r.add_app(r.tenant, second).await;
    let b = r
        .release_of(second, None, ReleaseKind::Publish, manifest(1))
        .await;
    let a = r
        .release_of(r.app, None, ReleaseKind::Rollback, manifest(1))
        .await;
    let k = keeper(&t, 0).0;
    let id = runs(&t, &k, &b, None).await;
    rounds(&[&k], IDLE * 2).await;
    assert_eq!(r.state(id).await, InstanceState::Running);
    assert_eq!((r.starts(), t.running(&a).await), (1, vec![]));
}

/// The plan changes while three apps wait for their turn: they do not start.
#[tokio::test]
async fn an_app_is_asked_again_when_its_turn_comes() {
    let e = eight().await;
    let (allows, plan) = plan(true);
    let k = Keeper::new(e.directory.clone(), plan, settings(), Default::default());
    rounds(&[&k], Duration::from_millis(300)).await;
    assert_eq!(e.running.0.load(Ordering::SeqCst), 5);
    allows.store(false, Ordering::SeqCst);
    e.go.add_permits(100);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(e.t.r.starts(), 5);
}

/// The waits of a crash loop grow, and a start that always fails waits the same.
#[tokio::test]
async fn an_app_that_does_not_stay_up_waits_longer_and_longer() {
    let ms = Duration::from_millis;
    let policy = RestartPolicy {
        crash: [ms(400), ms(800), ms(60_000), ms(60_000)],
        platform: Duration::ZERO,
        quiet: Duration::from_secs(600),
    };
    // The first start and the one at once, after 400 ms and after 800 ms more.
    for (broken, starts) in [(false, 4), (true, 3)] {
        let t = in_memory().await;
        t.r.always_on(None).await;
        t.r.driver.failing_starts.store(broken, Ordering::SeqCst);
        let d = t.r.replica_of(0, node22(&["exit:1"])).with_restarts(policy);
        let k = Keeper::new(d, plan(true).1, settings(), Default::default());
        rounds(&[&k], ms(200)).await;
        assert_eq!(t.r.starts(), starts - 2, "broken: {broken}");
        rounds(&[&k], ms(2300)).await;
        assert_eq!(t.r.starts(), starts, "broken: {broken}");
    }
}

#[tokio::test]
async fn an_app_that_stays_unhealthy_is_replaced() {
    let t = in_memory().await;
    let row = t.r.always_on(None).await;
    let hour = Duration::from_secs(3600);
    let d =
        t.r.replica_of(0, node22(&["unhealthy"]))
            .with_restarts(RestartPolicy {
                crash: [hour; 4],
                ..RestartPolicy::default()
            });
    let k = Keeper::new(d, plan(true).1, settings(), Default::default());
    let first = runs(&t, &k, &row, None).await;
    rounds(&[&k], Duration::from_millis(150)).await;
    assert_eq!(t.r.state(first).await, InstanceState::Running);
    let second = runs(&t, &k, &row, Some(first)).await;
    assert_eq!(t.r.state(first).await, InstanceState::Stopped);
    // The next one waits.
    rounds(&[&k], Duration::from_millis(900)).await;
    assert_eq!(t.r.state(second).await, InstanceState::Running);
    assert_eq!(t.r.starts(), 2);
}

/// The time in which an instance is unhealthy begins again when it slept.
#[tokio::test]
async fn an_unhealthy_instance_that_slept_gets_its_whole_time_again() {
    let t = in_memory().await;
    let row = t.r.always_on(None).await;
    let k = Keeper::new(
        t.r.replica_of(0, node22(&["unhealthy"])),
        plan(true).1,
        KeeperSettings {
            unhealthy_for: Duration::from_millis(800),
            ..settings()
        },
        Default::default(),
    );
    let id = runs(&t, &k, &row, None).await;
    rounds(&[&k], Duration::from_millis(100)).await;
    // Nobody touches an unhealthy instance. It sleeps for longer than the time that is left.
    sleeps(&t.r, id).await;
    assert_eq!(runs(&t, &k, &row, None).await, id);
    rounds(&[&k], Duration::from_millis(150)).await;
    assert_eq!(t.r.state(id).await, InstanceState::Running);
    assert_eq!(t.r.starts(), 1);
    runs(&t, &k, &row, Some(id)).await;
    assert_eq!(t.r.starts(), 2);
}

/// While the store does not answer, nothing starts and nothing stops.
#[tokio::test]
async fn a_store_that_does_not_answer_changes_nothing() {
    let store = Arc::new(crate::apps::store::memory::MemoryAppStore::new(None));
    let (tenant, user, app) = (TenantId::new(), UserId::new(), NodeId::new());
    let r = Replicas::new(vec![store.clone()], tenant, user, app).await;
    r.always_on(None).await;
    let d = r.replica_of(0, node22(&[]));
    let k = Keeper::new(d, plan(true).1, settings(), Default::default());
    store.faults.sandbox_reads.store(true, Ordering::SeqCst);
    rounds(&[&k], Duration::from_millis(100)).await;
    assert_eq!(r.starts(), 0);
    store.faults.sandbox_reads.store(false, Ordering::SeqCst);
    rounds(&[&k], Duration::from_millis(300)).await;
    assert_eq!(r.starts(), 1);
}
