//! The start check after a publish (card W-3f1, [`super::super::check`]): on the in-memory services,
//! with the memory driver behind a real sandbox directory.

use super::*;
use crate::apps::rollback::check::Times;
use crate::apps::sandboxes::{SandboxDirectory, SandboxLimit, SpecMaker, Upstream};
use crate::apps::store::{BindingKind, NewBinding, SlotClaim};
use crate::identity::app_sign_in::wire::UpstreamAnswer;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// What the next starts run.
#[derive(Clone)]
enum Program {
    Steps(Vec<String>),
    /// An image that the registry does not have.
    NoImage,
    /// The spec maker panics.
    Panics,
}

struct Checked {
    w: World,
    app: NodeId,
    row: DeploymentRow,
    program: Arc<Mutex<Program>>,
    maker: SpecMaker,
    /// The starts that were asked for.
    specs: Arc<AtomicUsize>,
}

fn steps(steps: &[Step]) -> Program {
    Program::Steps(command(steps))
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// Times that a test can wait for.
fn times() -> Times {
    Times {
        after_publish: time::Duration::ZERO,
        every: time::Duration::ZERO,
        settled: ms(300),
        start_allowance: ms(1500),
        hold: time::Duration::seconds(20),
        renew_every: ms(200),
    }
}

/// The manifest of an app with one binding; its health check may take one second.
fn manifest() -> Value {
    json!({
        "runtime": "node22",
        "health": { "timeout_seconds": 1 },
        "bindings": { "docs": { "path": "/Docs", "role": "view" } },
    })
}

impl Checked {
    /// A live version with a binding, published over an older one, that runs `program`.
    async fn new(program: Program) -> Self {
        Self::with(program, manifest(), None, ms(5000)).await
    }

    async fn with(
        program: Program,
        manifest: Value,
        limit: Option<SandboxLimit>,
        lease: Duration,
    ) -> Self {
        let mut w = world().await;
        let app = w.app("Checked").await;
        let first = w
            .release_node22_live(app, None, "first", 0, json!([]))
            .await;
        let row = w
            .release_node22_of(app, Some(first.id), "second", (0, json!([])), manifest)
            .await;
        let program = Arc::new(Mutex::new(program));
        let specs = Arc::new(AtomicUsize::new(0));
        let maker: SpecMaker = {
            let (program, specs) = (program.clone(), specs.clone());
            Arc::new(move |row: DeploymentRow| {
                specs.fetch_add(1, Ordering::SeqCst);
                let program = program.lock().unwrap().clone();
                Box::pin(async move { Some(spec_of(&row, program)) })
            })
        };
        let locator: crate::apps::sandboxes::Locator = Arc::new(|st| {
            Some(Upstream {
                host: format!("sandbox-{}.internal", st.id.0.simple()),
                port: 3000,
            })
        });
        let mut dir = SandboxDirectory::new(w.s.run_gate(), w.flaky.clone(), locator)
            .with_spec_maker(maker.clone())
            .with_lease(lease)
            .with_wait(ms(50));
        if let Some(limit) = limit {
            dir = dir.with_limit(limit);
        }
        w.s.sandboxes = Some(Arc::new(dir));
        w.s.apps.set_start_checks(true);
        w.s.apps.start_checks.set_times(times());
        let me = Self {
            w,
            app,
            row,
            program,
            maker,
            specs,
        };
        me.bind().await;
        me
    }

    /// The row of the binding `docs`, as the publish writes it after its release.
    async fn bind(&self) {
        let grant = NewBinding {
            id: Uuid::now_v7(),
            app_node_id: self.app,
            deployment_id: self.row.id,
            principal_id: self.app.0,
            name: "docs".into(),
            kind: BindingKind::Node,
            target_node_id: self.w.folder,
            role: Some(crate::authz::Role::View),
            api: None,
            scopes: Vec::new(),
            on_behalf_of_user: false,
        };
        self.w
            .s
            .apps
            .store()
            .grant_bindings(&self.w.o(), &*self.w.s.authz, vec![grant])
            .await
            .unwrap();
    }

    fn dir(&self) -> Arc<SandboxDirectory> {
        self.w.s.sandboxes.clone().unwrap()
    }

    fn q(&self) -> UpstreamQuery {
        UpstreamQuery {
            tenant_id: self.w.team.id,
            app_id: self.app,
            deployment_id: self.row.id,
            environment: AppEnv::Live,
        }
    }

    async fn visit(&self) -> UpstreamAnswer {
        self.dir().upstream(&self.q()).await.unwrap()
    }

    /// Visits until the instance serves.
    async fn ready(&self) {
        for _ in 0..200 {
            if matches!(self.visit().await, UpstreamAnswer::Ready { .. }) {
                return;
            }
            tokio::time::sleep(ms(20)).await;
        }
        panic!("the app never serves");
    }

    /// The instances of the live version that have not ended.
    async fn running(&self) -> Vec<InstanceId> {
        let identity = identity_of(&self.row);
        self.w.driver.instances_of(&identity).await.unwrap()
    }

    async fn slot(&self) -> Option<crate::apps::store::SandboxSlot> {
        self.w
            .s
            .apps
            .store()
            .sandbox_slot(self.w.team.id, self.row.id, Environment::Live)
            .await
            .unwrap()
    }

    async fn watch(&self) -> RollbackWatch {
        self.w.watch_of(self.row.id).await
    }

    /// One tick of the watcher; it does not wait for the check.
    async fn tick(&self) {
        let round = evaluate_once(&self.w.s, &AutoRollbackConfig::default())
            .await
            .unwrap();
        assert_eq!((round.errors, round.rolled_back), (0, 0));
    }

    /// A tick, and the end of the check it began.
    async fn check(&self) -> RollbackWatch {
        self.tick().await;
        tokio::time::timeout(Duration::from_secs(20), self.w.s.apps.background_idle())
            .await
            .expect("the check ends");
        self.watch().await
    }

    /// Waits until the slot is held by a start.
    async fn held(&self) {
        for _ in 0..200 {
            if self.slot().await.is_some_and(|s| s.pending.is_some())
                && !self.running().await.is_empty()
            {
                return;
            }
            tokio::time::sleep(ms(10)).await;
        }
        panic!("no start holds the slot");
    }

    fn starts(&self) -> usize {
        self.specs.load(Ordering::SeqCst)
    }

    /// Nothing is left of a start: no instance, a free slot, the watch without a claim.
    async fn nothing_left(&self) {
        assert!(self.running().await.is_empty(), "an instance is left");
        if let Some(slot) = self.slot().await {
            assert_eq!((slot.instance, slot.pending), (None, None));
        }
        let w = self.watch().await;
        assert_eq!((w.claim_token, w.claimed_until), (None, None));
        assert_eq!(w.state, RollbackWatchState::Watching);
    }
}

fn result(w: &RollbackWatch) -> (Option<&str>, i32, i32) {
    (w.check_result.as_deref(), w.check_starts, w.check_failures)
}

fn identity_of(row: &DeploymentRow) -> WorkloadIdentity {
    WorkloadIdentity {
        tenant: row.tenant_id,
        app: row.app_node_id,
        deployment: row.id,
        environment: RuntimeEnv::Live,
    }
}

fn spec_of(row: &DeploymentRow, program: Program) -> WorkloadSpec {
    let digest = OciDigest::parse(row.image_digest.as_deref().unwrap()).unwrap();
    let (image, command) = match program {
        Program::Steps(steps) => (digest, steps),
        Program::NoImage => (OciDigest::of(b"an image that is gone"), Vec::new()),
        Program::Panics => panic!("the spec maker panics (test)"),
    };
    WorkloadSpec {
        identity: identity_of(row),
        kind: WorkloadKind::Service(ServiceSpec {
            port: 3000,
            health: Some(HealthCheck {
                path: "/".into(),
                interval: ms(50),
                failure_threshold: 3,
            }),
            idle_timeout: None,
        }),
        image: ImageRef::Oci(image),
        command,
        env: Vec::new(),
        previous_secrets: Vec::new(),
        workload_token: SecretValue::new("start-check-token"),
        limits: Limits {
            cpu_millis: 250,
            memory_bytes: 64 << 20,
            disk_bytes: 64 << 20,
        },
        routes: Vec::new(),
        egress_allow: None,
    }
}

/// No visitor reaches the instance before `ok`, at this server or at another one; after it the same
/// instance serves, and nothing more is tried.
#[tokio::test]
async fn a_start_is_kept_from_visitors_until_it_is_healthy() {
    let c = Checked::new(steps(&[Step::Sleep(ms(400)), Step::Serve])).await;
    c.tick().await;
    c.held().await;
    let tried = c.running().await;
    assert_eq!(tried.len(), 1);
    // Another server of the platform, which knows nothing of the check.
    let other = SandboxDirectory::new(
        c.w.s.run_gate(),
        c.w.flaky.clone(),
        Arc::new(|_: &InstanceStatus| None),
    )
    .with_spec_maker(c.maker.clone())
    .with_wait(ms(50));
    let mut held = 0;
    while c.slot().await.unwrap().instance.is_none() {
        for dir in [&*c.dir(), &other] {
            let answer = dir.upstream(&c.q()).await.unwrap();
            // The start can end between the two reads.
            if c.slot().await.unwrap().instance.is_none() {
                assert_eq!(answer, UpstreamAnswer::Starting);
                held += 1;
            }
        }
    }
    assert!(held > 2, "the start was never held");
    c.w.s.apps.background_idle().await;
    assert_eq!(result(&c.watch().await), (Some("ok"), 1, 0));
    assert_eq!(c.running().await, tried, "the same instance serves");
    assert_eq!(c.slot().await.unwrap().instance, Some(tried[0].0));
    c.ready().await;
    assert_eq!(c.check().await.check_starts, 1, "checked again after ok");
    assert_eq!(c.starts(), 1);
}

/// A healthy live instance is `ok` without a start.
#[tokio::test]
async fn a_healthy_live_instance_needs_no_start() {
    let c = Checked::new(steps(&[Step::Serve])).await;
    c.ready().await;
    let live = c.running().await;
    assert_eq!(result(&c.check().await), (Some("ok"), 0, 0));
    assert_eq!((c.running().await, c.starts()), (live, 1));
}

/// Nothing starts beside a live instance that runs and is not healthy yet, or whose start another
/// server holds: the check waits.
#[tokio::test]
async fn nothing_starts_beside_a_live_instance() {
    let c = Checked::new(steps(&[Step::Sleep(ms(60_000)), Step::Serve])).await;
    // A visitor started it; it is not healthy yet, or its health check fails by now.
    c.visit().await;
    c.held_by_visitor().await;
    let live = c.running().await;
    for _ in 0..2 {
        assert_eq!(result(&c.check().await), (None, 0, 0));
    }
    assert_eq!((c.running().await, c.starts()), (live, 1));

    let c = Checked::new(steps(&[Step::Serve])).await;
    let claim = SlotClaim {
        pending: Uuid::now_v7(),
        token: Uuid::now_v7(),
        lease: Duration::from_secs(60),
        replaces: None,
        abandoned: None,
    };
    let store = c.w.s.apps.store();
    store
        .claim_sandbox_slot(c.w.team.id, c.row.id, Environment::Live, claim)
        .await
        .unwrap();
    assert_eq!(result(&c.check().await), (None, 0, 0));
    assert_eq!(c.slot().await.unwrap().pending, Some(claim.pending));
    assert_eq!(c.starts(), 0);

    // An instance that no slot names.
    let c = Checked::new(steps(&[Step::Serve])).await;
    let spec = spec_of(&c.row, steps(&[Step::Serve]));
    c.w.driver.start(spec).await.unwrap();
    assert_eq!(result(&c.check().await), (None, 0, 0));
    assert_eq!((c.running().await.len(), c.starts()), (1, 0));
}

impl Checked {
    async fn held_by_visitor(&self) {
        for _ in 0..200 {
            if self.slot().await.is_some_and(|s| s.instance.is_some()) {
                return;
            }
            tokio::time::sleep(ms(10)).await;
        }
        panic!("the visitor started nothing");
    }
}

/// An app without bindings started before the switch already, and a static app runs no code: `ok`
/// without a start.
#[tokio::test]
async fn an_app_without_bindings_gets_no_start() {
    let plain = json!({ "runtime": "node22" });
    let c = Checked::with(steps(&[Step::Serve]), plain, None, ms(5000)).await;
    assert_eq!(result(&c.check().await), (Some("ok"), 0, 0));
    assert_eq!((c.running().await.len(), c.starts()), (0, 0));
    let site = json!({ "runtime": "static", "bindings": manifest()["bindings"] });
    let c = Checked::with(steps(&[Step::Serve]), site, None, ms(5000)).await;
    assert_eq!(result(&c.check().await), (Some("ok"), 0, 0));
    assert_eq!(c.starts(), 0);
}

/// Only what the app did is `failed`. Two in a row end the check, and nothing of them is left.
#[tokio::test]
async fn an_app_that_ends_or_stays_unhealthy_failed() {
    for program in [
        steps(&[Step::Exit(1)]),
        steps(&[Step::Exit(0)]),
        steps(&[Step::Unhealthy]),
    ] {
        let c = Checked::new(program).await;
        for n in 1..=2 {
            assert_eq!(result(&c.check().await), (Some("failed"), n, n));
            c.nothing_left().await;
        }
        let w = c.check().await;
        assert_eq!(result(&w), (Some("failed"), 2, 2), "a third start");
        assert_eq!(c.starts(), 2);
        // The record decides nothing, and counts as no signal of the watch.
        assert_eq!((w.crash_count, w.unhealthy_count, w.attempts), (0, 0, 0));
        assert_eq!((w.suggested_at, w.last_crashed_instance), (None, None));
        assert_eq!(c.w.live_id(c.app).await, Some(c.row.id));
    }
}

/// One good start sets the failures back.
#[tokio::test]
async fn an_ok_ends_the_failures() {
    let c = Checked::new(steps(&[Step::Exit(1)])).await;
    assert_eq!(result(&c.check().await), (Some("failed"), 1, 1));
    *c.program.lock().unwrap() = steps(&[Step::Serve]);
    assert_eq!(result(&c.check().await), (Some("ok"), 2, 0));
}

/// An instance that the platform ended says nothing on the app.
#[tokio::test]
async fn a_killed_instance_is_unknown() {
    let c = Checked::new(steps(&[Step::Sleep(ms(60_000)), Step::Serve])).await;
    c.tick().await;
    c.held().await;
    let id = c.running().await[0];
    c.w.flaky.end_as(
        id,
        ExitStatus {
            code: None,
            reason: crate::runtime::ExitReason::Killed,
        },
    );
    c.w.s.apps.background_idle().await;
    assert_eq!(result(&c.watch().await), (Some("unknown"), 1, 0));
    c.nothing_left().await;
}

/// A start without a verdict in time is `unknown`, counted once, and leaves nothing.
#[tokio::test]
async fn a_start_that_outlasts_its_time_is_unknown() {
    let c = Checked::new(steps(&[Step::Sleep(ms(60_000)), Step::Serve])).await;
    assert_eq!(result(&c.check().await), (Some("unknown"), 1, 0));
    c.nothing_left().await;
}

/// A missing image, a runtime that does not answer and a panic are `unknown`.
#[tokio::test]
async fn a_fault_of_the_platform_is_unknown() {
    let c = Checked::new(Program::NoImage).await;
    assert_eq!(result(&c.check().await), (Some("unknown"), 1, 0));
    c.nothing_left().await;

    let c = Checked::new(Program::Panics).await;
    assert_eq!(result(&c.check().await), (Some("unknown"), 1, 0));
    c.nothing_left().await;

    let c = Checked::new(steps(&[Step::Sleep(ms(60_000)), Step::Serve])).await;
    c.tick().await;
    c.held().await;
    c.w.flaky.fail_status.store(true, Ordering::SeqCst);
    c.w.s.apps.background_idle().await;
    assert_eq!(result(&c.watch().await), (Some("unknown"), 1, 0));
    c.nothing_left().await;
}

/// Live bindings that are not written yet: no start, as the app would fail for that reason.
#[tokio::test]
async fn missing_bindings_are_unknown_without_a_start() {
    let mut two = manifest();
    two["bindings"]["more"] = json!({ "path": "/More", "role": "view" });
    let c = Checked::with(steps(&[Step::Exit(1)]), two, None, ms(5000)).await;
    assert_eq!(result(&c.check().await), (Some("unknown"), 0, 0));
    assert_eq!(c.starts(), 0);
}

/// A full workspace: no start, and the place of the app that runs stays its own. A check needs no
/// build slot, so a publish at the same time is not refused.
#[tokio::test]
async fn a_full_workspace_is_unknown_and_a_check_takes_no_build_slot() {
    let limit = Some(SandboxLimit::new(1, Duration::from_secs(600)));
    let slow = steps(&[Step::Sleep(ms(600)), Step::Serve]);
    let c = Checked::with(slow, manifest(), limit, ms(5000)).await;
    let store = c.w.s.apps.store();
    let other = c.w.app("Other").await;
    let busy =
        c.w.release_node22_live(other, None, "busy", 0, json!([]))
            .await;
    let claim = SlotClaim {
        pending: Uuid::now_v7(),
        token: Uuid::now_v7(),
        lease: Duration::from_secs(60),
        replaces: None,
        abandoned: None,
    };
    let (tenant, env) = (c.w.team.id, Environment::Live);
    assert_eq!(
        store
            .claim_sandbox_slot_within(tenant, busy.id, env, claim, 1, Duration::from_secs(60))
            .await
            .unwrap(),
        crate::apps::store::SlotClaimed::Claimed
    );
    assert_eq!(result(&c.check().await), (Some("unknown"), 0, 0));
    assert_eq!(c.starts(), 0);
    assert!(
        store
            .end_sandbox_start(tenant, busy.id, env, claim.token, None, None)
            .await
            .unwrap()
    );
    c.tick().await;
    c.held().await;
    let build = store
        .claim_build_slot(tenant, busy.id, Uuid::now_v7(), Duration::from_secs(60), 1)
        .await
        .unwrap();
    assert_eq!(build, crate::apps::store::Admission::Admitted);
    c.w.s.apps.background_idle().await;
    assert_eq!(result(&c.watch().await), (Some("ok"), 1, 0));
}

/// A lost lease ends the start: its instance goes, and no result is recorded for a slot that is
/// somebody else's.
#[tokio::test]
async fn a_lost_slot_ends_the_start() {
    let slow = steps(&[Step::Sleep(ms(60_000)), Step::Serve]);
    let c = Checked::with(slow, manifest(), None, ms(400)).await;
    c.tick().await;
    c.held().await;
    let store = c.w.s.apps.store();
    let i = Uuid::now_v7();
    store
        .put_sandbox_instance(c.w.team.id, c.row.id, Environment::Live, i, None)
        .await
        .unwrap();
    c.w.s.apps.background_idle().await;
    assert!(c.running().await.is_empty());
    let w = c.watch().await;
    assert_eq!((result(&w), w.claim_token), ((None, 1, 0), None));
    assert_eq!(c.slot().await.unwrap().instance, Some(i), "the new owner's");
}

/// The claim of the slot outlives its lease while the start runs.
#[tokio::test]
async fn the_slot_is_renewed_while_the_start_runs() {
    let slow = steps(&[Step::Sleep(ms(900)), Step::Serve]);
    let c = Checked::with(slow, manifest(), None, ms(400)).await;
    assert_eq!(result(&c.check().await), (Some("ok"), 1, 0));
    assert_eq!(c.running().await.len(), 1);
}

/// A watch that another tick took: the start ends and records nothing.
#[tokio::test]
async fn a_lost_watch_ends_the_start() {
    let c = Checked::new(steps(&[Step::Sleep(ms(60_000)), Step::Serve])).await;
    c.tick().await;
    c.held().await;
    let store = c.w.s.apps.store();
    let token = c.watch().await.claim_token;
    let (taken, until) = (Uuid::now_v7(), crate::now() + time::Duration::minutes(1));
    assert!(
        store
            .hand_over_rollback_watch(c.w.team.id, c.row.id, token, Some(taken), until)
            .await
            .unwrap()
    );
    c.w.s.apps.background_idle().await;
    assert!(c.running().await.is_empty());
    let w = c.watch().await;
    assert_eq!((result(&w), w.claim_token), ((None, 1, 0), Some(taken)));
}

/// An app that went to the trash, or a newer publish, while the check runs: nothing is left, and the
/// end of its instance is no fault of the app.
#[tokio::test]
async fn an_app_that_stops_serving_is_not_judged() {
    let slow = steps(&[Step::Sleep(ms(60_000)), Step::Serve]);
    let c = Checked::with(slow, manifest(), None, ms(400)).await;
    c.tick().await;
    c.held().await;
    let id = c.running().await[0];
    c.w.release_node22_live(c.app, Some(c.row.id), "third", 0, json!([]))
        .await;
    // Who stops it gives the program a signal, and it ends on its own.
    c.w.flaky.end_as(
        id,
        ExitStatus {
            code: Some(1),
            reason: crate::runtime::ExitReason::Completed,
        },
    );
    c.w.s.apps.background_idle().await;
    assert_eq!(result(&c.watch().await), (None, 1, 0));
    assert!(c.running().await.is_empty());
    let slot = c.slot().await.unwrap();
    assert_eq!((slot.instance, slot.pending), (None, None));
}

/// A server that stops ends the check, waits for the stop of its instance and gives the watch back;
/// a stopped server begins no check.
#[tokio::test]
async fn a_stopping_server_leaves_nothing() {
    let c = Checked::new(steps(&[Step::Sleep(ms(60_000)), Step::Serve])).await;
    c.tick().await;
    c.held().await;
    c.w.s.apps.stop_rounds();
    c.w.s.apps.background_idle().await;
    assert_eq!(result(&c.watch().await), (None, 1, 0));
    c.nothing_left().await;
    c.tick().await;
    assert_eq!(c.starts(), 1);
}

/// What a server that died left: its start stays counted, its instance is stopped by the next start,
/// and the watch is due again when the hold ran out.
#[tokio::test]
async fn the_next_start_stops_what_a_dead_server_left() {
    let c = Checked::new(steps(&[Step::Serve])).await;
    let store = c.w.s.apps.store();
    let claim = SlotClaim {
        pending: Uuid::now_v7(),
        token: Uuid::now_v7(),
        lease: Duration::ZERO,
        replaces: None,
        abandoned: None,
    };
    store
        .claim_sandbox_slot(c.w.team.id, c.row.id, Environment::Live, claim)
        .await
        .unwrap();
    let left = spec_of(&c.row, steps(&[Step::Serve]));
    c.w.driver
        .start_as(left, InstanceId(claim.pending))
        .await
        .unwrap();
    assert_eq!(result(&c.check().await), (Some("ok"), 1, 0));
    let running = c.running().await;
    assert_eq!(running.len(), 1);
    assert_ne!(running[0].0, claim.pending);
}

/// The crash of the instance that a check replaces is counted first, and the check goes on with the
/// same rule as a visitor's request.
#[tokio::test]
async fn a_replaced_crash_is_not_lost() {
    let c = Checked::new(steps(&[Step::Serve])).await;
    c.ready().await;
    let crashed = c.running().await[0];
    c.w.flaky.end_as(
        crashed,
        ExitStatus {
            code: Some(1),
            reason: crate::runtime::ExitReason::Completed,
        },
    );
    c.w.driver.stop(c.w.team.id, crashed).await.unwrap();
    let store = c.w.s.apps.store();
    let q = c.q();
    let free = c.dir().live_now(&q, None).await.unwrap();
    assert!(matches!(
        free,
        crate::apps::sandboxes::check::LiveNow::Free(_)
    ));
    let last = store
        .last_sandbox_crash(c.w.team.id, c.row.id, Environment::Live)
        .await
        .unwrap();
    assert_eq!(last.map(|(id, _)| id), Some(crashed.0));
}

/// Off by default: nothing is started or recorded.
#[tokio::test]
async fn without_the_setting_nothing_is_checked() {
    assert!(!world().await.s.apps.start_checks.on());
    let c = Checked::new(steps(&[Step::Serve])).await;
    c.w.s.apps.set_start_checks(false);
    let w = c.check().await;
    assert_eq!((result(&w), w.check_at), ((None, 0, 0), None));
    assert_eq!(c.starts(), 0);
}

/// When a check is due.
#[tokio::test]
async fn a_check_is_due_by_its_record() {
    let c = Checked::new(steps(&[Step::Serve])).await;
    let t = Times::default();
    let w = c.watch().await;
    let second = time::Duration::SECOND;
    let (at, due) = (w.published_at, super::super::check::due);
    assert!(!due(&w, at + 4 * second, &t));
    assert!(due(&w, at + 5 * second, &t));
    assert!(!due(&w, w.watch_until, &t));
    let with = |f: &dyn Fn(&mut RollbackWatch)| {
        let mut w = w.clone();
        f(&mut w);
        due(&w, at + 60 * second, &t)
    };
    assert!(with(&|_| {}));
    assert!(with(&|w| w.check_at = Some(at + 30 * second)));
    assert!(!with(&|w| w.check_at = Some(at + 31 * second)));
    assert!(with(&|w| w.check_result = Some("unknown".into())));
    assert!(!with(&|w| w.check_result = Some("ok".into())));
    assert!(with(&|w| (w.check_starts, w.check_failures) = (5, 1)));
    assert!(!with(&|w| w.check_starts = 6));
    assert!(!with(&|w| w.check_failures = 2));
}
