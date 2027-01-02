//! Unit and service tests for automatic rollback on server-side signals (card W-3c).

use super::*;
use crate::apps::deployments::{
    CreateDeployment, PublishDeployment, Published, SourceRequest, node22,
};
use crate::apps::settings::{RollbackInput, SettingsInput};
use crate::apps::store::{
    Archive, DeploymentSource, DeploymentState, GatewayMetricSlot, NewDeployment,
    ROLLBACK_WATCH_WINDOW, Release,
};
use crate::apps::{AppDeployment, AppParts, CreateApp};
use crate::identity::VerifiedLogin;
use crate::journal::EventType;
use crate::nodes::{NewNode, NodeKind, OnConflict};
use crate::runtime::program::{Step, command};
use crate::runtime::{
    HealthCheck, ImageRef, JobSpec, Limits, MemoryBuilder, MemoryDriver, MemoryRegistry,
    MemoryUsage, OciDigest, RuntimeDriver, SecretValue, ServiceSpec, WorkloadKind, WorkloadSpec,
};
use crate::telemetry::source::{BearerToken, BrowserSourceAuthenticator};
use crate::telemetry::{
    BrowserBatchInput, BrowserLogInput, BrowserMeta, LogBody, LogRecord, Severity, SourceIdentity,
};
use crate::tenants::Tenant;
use crate::{Services, UserId};
use serde_json::json;
use std::sync::Arc;

struct World {
    s: Services,
    team: Tenant,
    owner: UserId,
    folder: NodeId,
    registry: Arc<MemoryRegistry>,
    driver: Arc<MemoryDriver>,
    /// The runtime the services use: the memory driver, whose status reads can be made to
    /// fail.
    flaky: Arc<FlakyDriver>,
}

/// The memory driver, except that `status` fails while `fail_status` is set (an outage of the
/// runtime's API).
struct FlakyDriver {
    inner: Arc<MemoryDriver>,
    fail_status: std::sync::atomic::AtomicBool,
    /// When set, the next stop waits for it before it stops.
    stop_gate: std::sync::Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// The last instance started.
    last_started: std::sync::Mutex<Option<InstanceId>>,
    /// The status of this instance says that it ended so.
    ended: std::sync::Mutex<Option<(InstanceId, ExitStatus)>>,
}

impl FlakyDriver {
    fn end_as(&self, id: InstanceId, exit: ExitStatus) {
        *self.ended.lock().unwrap() = Some((id, exit));
    }
}

#[async_trait::async_trait]
impl RuntimeDriver for FlakyDriver {
    fn name(&self) -> &str {
        self.inner.name()
    }
    async fn start(
        &self,
        spec: WorkloadSpec,
    ) -> std::result::Result<crate::runtime::InstanceStatus, crate::runtime::RuntimeError> {
        let status = self.inner.start(spec).await?;
        *self.last_started.lock().unwrap() = Some(status.id);
        Ok(status)
    }
    async fn start_as(
        &self,
        spec: WorkloadSpec,
        id: InstanceId,
    ) -> std::result::Result<crate::runtime::InstanceStatus, crate::runtime::RuntimeError> {
        self.inner.start_as(spec, id).await
    }
    async fn status(
        &self,
        tenant: TenantId,
        instance: InstanceId,
    ) -> std::result::Result<crate::runtime::InstanceStatus, crate::runtime::RuntimeError> {
        if self.fail_status.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(crate::runtime::RuntimeError::Unavailable {
                reason: "the runtime's API does not answer".into(),
            });
        }
        let mut st = self.inner.status(tenant, instance).await?;
        if let Some((id, exit)) = *self.ended.lock().unwrap()
            && id == instance
        {
            st.state = InstanceState::Exited(exit);
        }
        Ok(st)
    }
    async fn instances_of(
        &self,
        identity: &WorkloadIdentity,
    ) -> std::result::Result<Vec<InstanceId>, crate::runtime::RuntimeError> {
        self.inner.instances_of(identity).await
    }
    async fn stop(
        &self,
        tenant: TenantId,
        instance: InstanceId,
    ) -> std::result::Result<(), crate::runtime::RuntimeError> {
        let gate = self.stop_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        self.inner.stop(tenant, instance).await
    }
    async fn touch(
        &self,
        tenant: TenantId,
        instance: InstanceId,
    ) -> std::result::Result<(), crate::runtime::RuntimeError> {
        self.inner.touch(tenant, instance).await
    }
    async fn wake(
        &self,
        tenant: TenantId,
        instance: InstanceId,
    ) -> std::result::Result<crate::runtime::InstanceStatus, crate::runtime::RuntimeError> {
        self.inner.wake(tenant, instance).await
    }
    async fn logs(
        &self,
        tenant: TenantId,
        instance: InstanceId,
        after: Option<u64>,
        limit: usize,
    ) -> std::result::Result<Vec<crate::runtime::LogLine>, crate::runtime::RuntimeError> {
        self.inner.logs(tenant, instance, after, limit).await
    }
    async fn rotate_token(
        &self,
        tenant: TenantId,
        instance: InstanceId,
        token: SecretValue,
    ) -> std::result::Result<(), crate::runtime::RuntimeError> {
        self.inner.rotate_token(tenant, instance, token).await
    }
}

fn ctx(tenant: TenantId, user: UserId) -> Context {
    Context {
        tenant,
        actor: Actor::user(user),
        scope: None,
        idempotency_key: None,
    }
}

fn login(name: &str) -> VerifiedLogin {
    let run = Uuid::now_v7().simple().to_string();
    VerifiedLogin {
        issuer: "https://test.ruum.localhost".into(),
        subject: format!("{name}-{run}"),
        email: Some(format!("{name}-{run}@example.test")),
        email_verified: true,
        name: Some(name.into()),
        id_token: None,
    }
}

async fn world() -> World {
    let (s, handles) = Services::in_memory_with_handles();
    world_on(s, AppParts::memory(Some(handles.journal))).await
}

async fn world_on(mut s: Services, mut parts: AppParts) -> World {
    let registry = MemoryRegistry::new();
    let runtime_usage = Arc::new(MemoryUsage::new());
    let driver = Arc::new(MemoryDriver::new(registry.clone(), runtime_usage.clone()));
    let flaky = Arc::new(FlakyDriver {
        inner: driver.clone(),
        fail_status: std::sync::atomic::AtomicBool::new(false),
        stop_gate: std::sync::Mutex::new(None),
        last_started: std::sync::Mutex::new(None),
        ended: std::sync::Mutex::new(None),
    });
    parts.runtime = flaky.clone();
    crate::apps::install(&mut s, parts).unwrap();
    s.apps.set_node22(node22::Node22 {
        builder: Arc::new(MemoryBuilder::new(registry.clone(), runtime_usage)),
        settings: node22::Node22Settings {
            start_wait: Duration::from_secs(5),
            ..Default::default()
        },
        tokens: None,
    });
    let owner = s.identity.upsert_from_login(&login("owner")).await.unwrap();
    let team = s
        .tenants
        .create_team(&Actor::user(owner.id), "Rollback Club".into())
        .await
        .unwrap();
    let o = ctx(team.id, owner.id);
    let folder = s
        .nodes
        .create(
            &o,
            NewNode {
                parent_id: team.root_node_id,
                name: "Projects".into(),
                kind: NodeKind::Folder,
                node_type: None,
                link: None,
                on_conflict: OnConflict::Fail,
            },
        )
        .await
        .unwrap()
        .value
        .id;
    World {
        s,
        team,
        owner: owner.id,
        folder,
        registry,
        driver,
        flaky,
    }
}

impl World {
    fn o(&self) -> Context {
        ctx(self.team.id, self.owner)
    }

    async fn app(&self, name: &str) -> NodeId {
        self.s
            .apps
            .create(
                &self.o(),
                CreateApp {
                    reuse_retired_address: false,
                    parent_id: self.folder,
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

    async fn folder_with(&self, name: &str, files: &[(&str, &[u8])]) -> NodeId {
        let c = self.o();
        let dir = self
            .s
            .nodes
            .create(
                &c,
                NewNode {
                    parent_id: self.folder,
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
            .id;
        for (fname, data) in files {
            let file = self
                .s
                .nodes
                .create(
                    &c,
                    NewNode {
                        parent_id: dir,
                        name: (*fname).into(),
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
            self.s
                .transfers
                .put_content(&c, file, bytes::Bytes::copy_from_slice(data), None, None)
                .await
                .unwrap();
        }
        dir
    }

    async fn watch_of(&self, id: Uuid) -> RollbackWatch {
        self.s
            .apps
            .store()
            .get_rollback_watch(self.team.id, id)
            .await
            .unwrap()
            .unwrap()
    }

    async fn prove(&self, id: Uuid) {
        let store = self.s.apps.store();
        let watch = store
            .get_rollback_watch(self.team.id, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            evaluate_watch(
                &self.s,
                &watch,
                &AutoRollbackConfig::default(),
                watch.watch_until
            )
            .await
            .unwrap(),
            WatchOutcome::Passed
        );
    }

    async fn proven_static(&self, app: NodeId, tag: &str, html: &str) -> AppDeployment {
        self.publish_static(app, &format!("{tag}-first"), "<p>initial</p>")
            .await;
        let release = self.publish_static(app, tag, html).await;
        self.prove(release.id).await;
        self.used(app, release.id).await;
        release
    }

    async fn proven_node(&self, app: NodeId) -> DeploymentRow {
        let first = self
            .release_node22_live(app, None, "first", 0, json!([]))
            .await;
        let release = self
            .release_node22_live(app, Some(first.id), "v1", 0, json!([]))
            .await;
        self.prove(release.id).await;
        self.used(app, release.id).await;
        release
    }

    async fn publish_static(&self, app: NodeId, tag: &str, html: &str) -> AppDeployment {
        let c = self.o();
        let dir = self
            .folder_with(
                tag,
                &[
                    ("app.yaml", b"runtime: static\n"),
                    ("index.html", html.as_bytes()),
                ],
            )
            .await;
        let dep = self
            .s
            .apps
            .create_deployment(
                &c,
                app,
                CreateDeployment {
                    source: SourceRequest {
                        kind: "folder".into(),
                        node_id: dir,
                        version_id: None,
                    },
                    label: Some(tag.into()),
                    draft: None,
                },
            )
            .await
            .unwrap();
        for _ in 0..200 {
            let d = self
                .s
                .apps
                .get_deployment(&c, app, dep.id, Duration::from_millis(100))
                .await
                .unwrap();
            if !d.state.is_moving() {
                assert_eq!(d.state, DeploymentState::Ready, "{:?}", d.stages);
                break;
            }
        }
        match self
            .s
            .apps
            .publish_deployment(
                &c,
                app,
                dep.id,
                PublishDeployment::default(),
                "https://ruum.test",
            )
            .await
            .unwrap()
        {
            Published::Live(live) => *live,
            Published::ApprovalRequired(_) => panic!("user publish should not need approval"),
        }
    }

    /// Releases a live node22 deployment directly through the store with a registered OCI digest,
    /// returning the new live deployment row.
    async fn release_node22_live(
        &self,
        app: NodeId,
        expected_live: Option<Uuid>,
        label: &str,
        migrations_applied: usize,
        migrations_json: Value,
    ) -> DeploymentRow {
        let manifest = json!({ "runtime": "node22" });
        let migrations = (migrations_applied, migrations_json);
        self.release_node22_of(app, expected_live, label, migrations, manifest)
            .await
    }

    /// [`World::release_node22_live`] with a manifest.
    async fn release_node22_of(
        &self,
        app: NodeId,
        expected_live: Option<Uuid>,
        label: &str,
        (migrations_applied, migrations_json): (usize, Value),
        manifest: Value,
    ) -> DeploymentRow {
        let id = Uuid::now_v7();
        let digest = OciDigest::of(format!("{app}-{label}-{id}").as_bytes());
        let identity = WorkloadIdentity {
            tenant: self.team.id,
            app,
            deployment: id,
            environment: RuntimeEnv::Live,
        };
        self.registry.push(&identity, &digest);
        let released = self
            .s
            .apps
            .store()
            .release(
                &self.o(),
                NewDeployment {
                    id,
                    app_node_id: app,
                    environment: Environment::Live,
                    state: DeploymentState::Live,
                    short_id: super::super::slugs::short_id(),
                    label: Some(label.into()),
                    draft: None,
                    source: DeploymentSource {
                        kind: "file".into(),
                        node_id: None,
                        version_id: None,
                        files: None,
                    },
                    archive: Archive {
                        content_hash: *blake3::hash(label.as_bytes()).as_bytes(),
                        size: 32,
                        chunks: vec![1, 2, 3],
                    },
                    manifest: Some(manifest),
                    stages: json!([]),
                    migrations: migrations_json,
                    published_from: None,
                    expires_at: None,
                    image_digest: Some(digest.as_str().to_owned()),
                    new_chunks: Vec::new(),
                },
                Release {
                    kind: ReleaseKind::Publish,
                    expected_live,
                    restored_from: None,
                    rollback_of: None,
                    approval_id: None,
                    migrations_applied,
                    rollback: None,
                },
            )
            .await
            .unwrap();
        released.deployment
    }

    /// Stores one gateway slot of `deployment`: `requests` with `errors` app 5xx, from
    /// `visitors` admitted visitors of whom `error_visitors` got an error.
    #[allow(clippy::too_many_arguments)]
    async fn record(
        &self,
        app: NodeId,
        deployment: Uuid,
        slot_at: OffsetDateTime,
        requests: u64,
        errors: u64,
        visitors: u64,
        error_visitors: u64,
    ) -> usize {
        self.s
            .apps
            .store()
            .record_gateway_metrics(
                self.team.id,
                &[GatewayMetricSlot {
                    tenant_id: self.team.id,
                    app_node_id: app,
                    deployment_id: deployment,
                    gateway_id: Uuid::now_v7(),
                    slot_at,
                    requests,
                    upstream_5xx: errors,
                    gateway_5xx: 0,
                    sources: visitors,
                    error_sources: error_visitors,
                    anonymous: false,
                    anonymous_error: false,
                    people: visitors,
                    error_people: error_visitors.min(errors),
                }],
                crate::now(),
            )
            .await
            .unwrap()
    }

    /// Twenty people use the live release `id` without an error: the data of the hour before the
    /// next publish.
    async fn used(&self, app: NodeId, id: Uuid) {
        assert_eq!(self.record(app, id, crate::now(), 20, 0, 20, 0).await, 1);
    }

    async fn live_id(&self, app: NodeId) -> Option<Uuid> {
        self.s
            .apps
            .store()
            .get_app(self.team.id, app)
            .await
            .unwrap()
            .and_then(|a| a.live_deployment_id)
    }

    async fn rolled_back_entries(&self, app: NodeId) -> Vec<crate::journal::JournalEntry> {
        self.s
            .journal
            .read(&self.o(), None, 1000)
            .await
            .unwrap()
            .items
            .into_iter()
            .filter(|e| e.node_id == Some(app) && e.event == EventType::AppRolledBack)
            .collect()
    }
}

/// Totals of `visitors` admitted visitors, `error_visitors` of them with an error, and
/// `requests` requests (all of them failing when `failing`).
fn totals(visitors: u64, error_visitors: u64, requests: u64, failing: u64) -> GatewayMetricTotals {
    GatewayMetricTotals {
        min_upstream_error_visitors: error_visitors.min(failing),
        requests,
        gateway_5xx: 0,
        upstream_5xx: failing,
        sources: visitors,
        error_sources: error_visitors,
        anonymous: false,
        anonymous_error: false,
        people: visitors,
        error_people: error_visitors.min(failing),
    }
}

#[test]
fn error_rate_threshold_rules() {
    let cfg = AutoRollbackConfig::default();
    let zero = GatewayMetricTotals::default();

    // Fewer than five visitors with an error: never, however many requests failed.
    assert!(evaluate_error_rate(zero, totals(4, 4, 10_000, 10_000), 3.0, &cfg).is_none());
    // One person plus every anonymous visitor (one visitor together) with 100,000 failures.
    let one_person_and_anonymous = GatewayMetricTotals {
        anonymous: true,
        anonymous_error: true,
        ..totals(1, 1, 100_000, 100_000)
    };
    assert_eq!(one_person_and_anonymous.visitors_with_errors(), 2);
    assert!(evaluate_error_rate(zero, one_person_and_anonymous, 3.0, &cfg).is_none());
    // At or below 1 % of the visitors: never.
    assert!(evaluate_error_rate(zero, totals(1_000, 10, 5_000, 10), 3.0, &cfg).is_none());
    // Five of 100 visitors (5 %) with no errors before: fires.
    let t = evaluate_error_rate(zero, totals(100, 5, 400, 5), 3.0, &cfg).unwrap();
    assert_eq!(t.reason(), RollbackReason::ErrorRate);
    assert_eq!(t.error_rates(), (Some(0.0), Some(0.05)));
    // With 5 % of the visitors failing before and factor 3: 14 % stays, 15 % fires.
    let base = totals(200, 10, 1_000, 10);
    assert!(evaluate_error_rate(base, totals(100, 14, 300, 14), 3.0, &cfg).is_none());
    assert!(evaluate_error_rate(base, totals(100, 15, 300, 15), 3.0, &cfg).is_some());

    // Kimi finding 3: a flood of good requests does not dilute the rule. One visitor sends a
    // million good requests; five of the other six visitors fail: fires, although the share
    // of failed requests is tiny.
    let diluted = totals(7, 5, 1_000_005, 5);
    assert!(diluted.errors_5xx() as f64 / (diluted.requests as f64) < 0.0001);
    assert!(evaluate_error_rate(zero, diluted, 3.0, &cfg).is_some());
    // And a flood of failing requests of one visitor before the publish does not raise the
    // baseline enough to block a real failure: it is one visitor of many.
    let noisy_base = GatewayMetricTotals {
        anonymous: true,
        anonymous_error: true,
        ..totals(99, 0, 1_000_000, 900_000)
    };
    assert!(evaluate_error_rate(noisy_base, totals(50, 10, 200, 40), 3.0, &cfg).is_some());
}

/// Decision 0011-3: only visitors with an error of the app itself count, never more of them than
/// there are. The totals say only how many errors of each kind and how many visitors with any.
#[test]
fn gateway_errors_never_stand_for_errors_of_the_app() {
    let cfg = AutoRollbackConfig::default();
    let zero = GatewayMetricTotals::default();
    let fires = |t: GatewayMetricTotals| evaluate_error_rate(zero, t, 3.0, &cfg).is_some();
    let mixed = |visitors: u64, app: u64, gateway: u64| GatewayMetricTotals {
        gateway_5xx: gateway,
        upstream_5xx: app,
        min_upstream_error_visitors: visitors.saturating_sub(gateway).min(app),
        error_people: visitors.saturating_sub(gateway).min(app),
        ..totals(20, visitors, 100, 0)
    };
    // Five people met the instance that one of them crashed.
    assert!(!fires(mixed(5, 0, 5)));
    // One person made 1,000 errors of the app, four others met the crashed instance.
    assert!(!fires(mixed(5, 1_000, 4)));
    // One person made all errors, also as many as one likes at the gateway.
    assert!(!fires(mixed(1, 1_000, 0)));
    assert!(!fires(mixed(1, 1_000, 1_000)));
    // Five people got errors of the app, also when a sixth met a gateway error.
    assert!(fires(mixed(5, 5, 0)));
    assert!(fires(mixed(6, 6, 1)));
    assert!(!fires(mixed(4, 4, 0)));
}

/// Card W-3e: partner keys, agents and apps are in the share, and never in the floor. Neither are
/// people with an error of the gateway only, nor the people of an older gateway's report, which
/// names none. All of them are a hint; anonymous visitors alone are not.
#[test]
fn only_people_with_an_error_of_the_app_are_proof() {
    let cfg = AutoRollbackConfig::default();
    let before = totals(20, 0, 100, 0);
    assert!(enough_before(before, &cfg));
    assert!(!enough_before(totals(4, 0, 100, 0), &cfg));
    let judge = |after| {
        (
            evaluate_error_rate(before, after, 3.0, &cfg).is_some(),
            evaluate_hint(before, after, 3.0, &cfg).is_some(),
        )
    };
    let all = totals(20, 20, 100, 100);
    assert_eq!(judge(all), (true, true));
    let few_people = GatewayMetricTotals {
        people: 4,
        error_people: 4,
        ..all
    };
    assert_eq!(judge(few_people), (false, true));
    let older_gateway = GatewayMetricTotals {
        people: 0,
        error_people: 0,
        ..all
    };
    assert_eq!(judge(older_gateway), (false, true));
    assert!(!enough_before(older_gateway, &cfg));
    let only_gateway_errors = GatewayMetricTotals {
        gateway_5xx: 20,
        upstream_5xx: 0,
        min_upstream_error_visitors: 0,
        error_people: 0,
        ..all
    };
    assert_eq!(judge(only_gateway_errors), (false, true));
    // Partner keys with good answers stay in the share: 5 of 1,000 visitors is not over 1 %.
    let many_keys = GatewayMetricTotals {
        people: 5,
        ..totals(1_000, 5, 2_000, 5)
    };
    assert_eq!(judge(many_keys), (false, false));
    // Everybody has the same errors as before: no rise.
    let same = totals(20, 5, 100, 100);
    assert!(evaluate_hint(same, same, 3.0, &cfg).is_none());
    let anonymous = GatewayMetricTotals {
        anonymous: true,
        anonymous_error: true,
        ..totals(0, 0, 10_000, 10_000)
    };
    assert_eq!(judge(anonymous), (false, false));
}

/// Card W-3d, rollout: a plan that the release before stored still reads.
#[test]
fn an_issue_plan_of_the_release_before_still_reads() {
    let plan: IssuePlan = serde_json::from_value(json!({
        "kind": "rolled_back", "what": "high 5xx error rate after publish", "signal": "s",
        "restored_from": Uuid::nil(),
    }))
    .unwrap();
    assert!(plan.skipped.is_empty());
    assert_eq!(plan.restored_from, Some(Uuid::nil()));
}

#[test]
fn only_exits_the_app_caused_are_crashes() {
    // Review finding 2: the platform's stops never count.
    assert!(is_app_crash(ExitStatus::completed(1)));
    assert!(is_app_crash(ExitStatus::completed(0)));
    assert!(is_app_crash(ExitStatus::of(ExitReason::OutOfMemory)));
    assert!(!is_app_crash(ExitStatus::of(ExitReason::Killed)));
    assert!(!is_app_crash(ExitStatus::of(ExitReason::TimedOut)));
}

#[tokio::test]
async fn first_publish_has_no_rollback_watch() {
    let w = world().await;
    let app = w.app("first").await;
    let v1 = w.publish_static(app, "v1", "<h1>v1</h1>").await;

    // Off for apps without a previous version.
    assert!(
        w.s.apps
            .store()
            .get_rollback_watch(w.team.id, v1.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(w.record(app, v1.id, crate::now(), 50, 50, 20, 20).await, 1);
    let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 0);
    assert_eq!(w.live_id(app).await, Some(v1.id));
}

#[tokio::test]
async fn burst_of_5xx_rolls_back_writes_app_actor_event_and_opens_issue() {
    let w = world().await;
    let app = w.app("shop").await;
    let v1 = w.proven_static(app, "v1", "<h1>v1</h1>").await;
    // Baseline on v1 while it is live: 100 visitors, no errors.
    let now = crate::now();
    assert_eq!(
        w.record(app, v1.id, now - time::Duration::minutes(5), 400, 0, 100, 0)
            .await,
        1
    );
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    // After the publish: 10 of 25 visitors get server errors.
    assert_eq!(w.record(app, v2.id, crate::now(), 60, 30, 25, 10).await, 1);

    let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 1);

    // Live switched to a new release restoring v1; v2 is marked `rolled_back`.
    let new_live_id = w.live_id(app).await.unwrap();
    assert_ne!(new_live_id, v2.id);
    let new_live =
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, new_live_id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(new_live.published_from, Some(v1.id));
    let replaced =
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, v2.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(replaced.state, DeploymentState::RolledBack);

    // Journal has `app.rolled_back` with actor `{kind: app, id: app}`, `on_behalf_of: null`,
    // `reason: "error_rate"`, and both error rates.
    let entries = w.rolled_back_entries(app).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].actor.actor.kind, PrincipalKind::App);
    assert_eq!(entries[0].actor.actor.id, PrincipalId(app.0));
    assert_eq!(entries[0].actor.on_behalf_of, None);
    assert_eq!(entries[0].data["from_deployment_id"], json!(v2.id));
    assert_eq!(entries[0].data["to_deployment_id"], json!(new_live_id));
    assert_eq!(entries[0].data["reason"], "error_rate");
    assert_eq!(entries[0].data["error_rate_before"], json!(0.0));
    assert_eq!(entries[0].data["error_rate_after"], json!(0.4));

    // Issue was opened with actor "the app" and linked on the watch row.
    let watch =
        w.s.apps
            .store()
            .get_rollback_watch(w.team.id, v2.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(watch.state, RollbackWatchState::RolledBack);
    assert_eq!(watch.rolled_back_to_id, Some(new_live_id));
    let issue_id = watch.issue_node_id.expect("rollback issue opened");
    let issue = w.s.issues.get(&w.s, &w.o(), issue_id).await.unwrap();
    assert_eq!(issue.content.source, IssueSource::Monitoring);
    assert_eq!(issue.content.links.app_id, Some(app));
    assert_eq!(issue.content.links.deployment_id, Some(v2.id));
    assert_eq!(issue.node.created_by.actor.kind, PrincipalKind::App);
    assert_eq!(issue.node.created_by.actor.id, PrincipalId(app.0));
    assert_eq!(issue.node.created_by.on_behalf_of, None);
    assert!(issue.content.body.contains(&v2.id.to_string()));

    // No ping-pong loop: the rollback release itself created no new watch.
    assert!(
        w.s.apps
            .store()
            .get_rollback_watch(w.team.id, new_live_id)
            .await
            .unwrap()
            .is_none()
    );
    let round2 = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round2.checked, 0);
}

/// A space over its usage cap (card I-8) starts no release: the watch ends as blocked, and the
/// issue says why.
#[tokio::test]
async fn a_usage_cap_stops_an_automatic_rollback() {
    use crate::usage::caps::{MeterCaps, UsageCaps};
    use crate::usage::{Charged, Meter, UsageEvent, UsageParts, UsageService};
    let mut w = world().await;
    let app = w.app("shop").await;
    let v1 = w.proven_static(app, "v1", "<h1>v1</h1>").await;
    let before = crate::now() - time::Duration::minutes(5);
    w.record(app, v1.id, before, 400, 0, 100, 0).await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    w.record(app, v2.id, crate::now(), 60, 30, 25, 10).await;
    let event = UsageEvent {
        tenant: w.team.id,
        app,
        deployment: None,
        charged: Charged::App,
        meter: Meter::EgressBytes,
        quantity: 10,
        at: crate::now(),
    };
    w.s.apps.usage().record(event).await.unwrap();
    w.s.usage.flush().await;
    let parts = UsageParts::new(w.s.usage.store().clone());
    let capped = UsageService::new(parts, w.s.apps.clone()).with_caps(|_| UsageCaps {
        space: MeterCaps {
            egress_bytes: Some(10),
            ..MeterCaps::OFF
        },
        ..UsageCaps::OFF
    });
    capped.enforce(crate::now()).await.unwrap();
    w.s.usage = Arc::new(capped);
    let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!((round.rolled_back, round.rollback_blocked), (0, 1));
    assert_eq!(w.live_id(app).await, Some(v2.id));
}

#[tokio::test]
async fn visitor_4xx_flood_and_browser_events_never_trigger_rollback() {
    let w = world().await;
    let app = w.app("public-site").await;
    let _v1 = w.publish_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;

    // 1. Visitor flood of 200 4xx responses from the app's own handler (no 5xx).
    assert_eq!(w.record(app, v2.id, crate::now(), 200, 0, 50, 0).await, 1);

    // 2. Forged burst of 40 browser error events through `ingest_browser`.
    let auth = BrowserSourceAuthenticator::with_token(SecretValue::new(
        "test-browser-token-0123456789abcdef",
    ));
    let proof = auth
        .authenticate(Some(&BearerToken::new(
            "test-browser-token-0123456789abcdef",
        )))
        .unwrap();
    let logs: Vec<BrowserLogInput> = (0..40)
        .map(|i| BrowserLogInput {
            record: LogRecord {
                time: crate::now(),
                severity: Severity::Error,
                body: LogBody::Text(format!("TypeError: forged browser error {i}")),
                attributes: Vec::new(),
            },
            kind: "error".into(),
            route: Some("/".into()),
            trace_id: None,
        })
        .collect();
    w.s.telemetry
        .ingest_browser(
            &w.s,
            &proof,
            &SourceIdentity {
                tenant: w.team.id,
                app,
                deployment: v2.id,
                environment: RuntimeEnv::Live,
            },
            &BrowserMeta {
                app_host: Some("public-site.rollback-club.ruumapps.localhost".into()),
                browser: Some("Chrome".into()),
                visit: "visit-1".into(),
                user: "anon:attacker".into(),
            },
            BrowserBatchInput {
                logs,
                metrics: Vec::new(),
            },
            Arc::new(Vec::new()),
        )
        .await
        .unwrap();

    let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 0);
    assert_eq!(round.still_watching, 1);
    assert_eq!(w.live_id(app).await, Some(v2.id));
    assert!(w.rolled_back_entries(app).await.is_empty());
}

#[tokio::test]
async fn disabled_setting_and_window_expiry_are_honored() {
    let w = world().await;
    let app = w.app("opt-out").await;
    let _v1 = w.publish_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;

    // Disable automatic rollback for this app.
    w.s.apps
        .update_settings(
            &w.o(),
            app,
            SettingsInput {
                auto_rollback: Some(RollbackInput {
                    enabled: Some(false),
                    error_rate_factor: None,
                }),
                ..SettingsInput::default()
            },
            None,
        )
        .await
        .unwrap();

    assert_eq!(w.record(app, v2.id, crate::now(), 50, 50, 10, 10).await, 1);

    let watch =
        w.s.apps
            .store()
            .get_rollback_watch(w.team.id, v2.id)
            .await
            .unwrap()
            .unwrap();
    let outcome = evaluate_watch(&w.s, &watch, &AutoRollbackConfig::default(), crate::now())
        .await
        .unwrap();
    assert_eq!(outcome, WatchOutcome::Disabled);
    assert_eq!(w.live_id(app).await, Some(v2.id));

    // Past the 15-minute watch window, the watch closes as Passed.
    let later = watch.published_at + ROLLBACK_WATCH_WINDOW + time::Duration::seconds(1);
    let outcome = evaluate_watch(&w.s, &watch, &AutoRollbackConfig::default(), later)
        .await
        .unwrap();
    assert_eq!(outcome, WatchOutcome::Passed);
}

#[tokio::test]
async fn one_live_crash_keeps_the_watch_active() {
    check_one_live_crash(&world().await).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn one_live_crash_keeps_the_postgres_watch_active(
    _opts: sqlx::postgres::PgPoolOptions,
    connect: sqlx::postgres::PgConnectOptions,
) {
    crate::identity::tests::with_detached_test_pool(connect, |pool| async move {
        let s = crate::nodes::copy_limits_tests::pg_services(pool.clone());
        check_one_live_crash(&world_on(s, AppParts::postgres(pool)).await).await;
    })
    .await;
}

async fn check_one_live_crash(w: &World) {
    let app = w.app("crashing-node").await;
    let v1 = w.proven_node(app).await;
    let v2 = w
        .release_node22_live(app, Some(v1.id), "v2", 0, json!([]))
        .await;

    // Start a live sandbox instance for v2 that crashes immediately with exit code 1.
    let digest = OciDigest::parse(v2.image_digest.as_deref().unwrap()).unwrap();
    let spec = WorkloadSpec {
        identity: WorkloadIdentity {
            tenant: w.team.id,
            app,
            deployment: v2.id,
            environment: RuntimeEnv::Live,
        },
        kind: WorkloadKind::Service(ServiceSpec {
            port: 3000,
            health: None,
            idle_timeout: None,
        }),
        image: ImageRef::Oci(digest),
        command: command(&[Step::Exit(1)]),
        env: Vec::new(),
        previous_secrets: Vec::new(),
        workload_token: SecretValue::new("tok"),
        limits: Limits {
            cpu_millis: 250,
            memory_bytes: 128 * 1024 * 1024,
            disk_bytes: 64 * 1024 * 1024,
        },
        routes: Vec::new(),
        egress_allow: None,
    };
    let inst = w.driver.start(spec).await.unwrap();
    w.s.apps
        .store()
        .put_sandbox_instance(w.team.id, v2.id, Environment::Live, inst.id.0, None)
        .await
        .unwrap();

    // Wait for the MemoryDriver program to finish and transition to `Exited(1)`.
    for _ in 0..100 {
        let st = w.driver.status(w.team.id, inst.id).await.unwrap();
        if matches!(st.state, InstanceState::Exited(_)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!((round.rolled_back, round.still_watching), (0, 1));
    assert_eq!(
        w.s.apps
            .store()
            .get_rollback_watch(w.team.id, v2.id)
            .await
            .unwrap()
            .unwrap()
            .crash_count,
        1
    );
    assert_eq!(w.live_id(app).await, Some(v2.id));
    assert!(w.rolled_back_entries(app).await.is_empty());

    // Still down at the end of the window: it stays live, it is not proven, and an issue says why.
    let store = w.s.apps.store();
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    let end = watch.watch_until;
    assert!(matches!(
        evaluate_watch(&w.s, &watch, &AutoRollbackConfig::default(), end)
            .await
            .unwrap(),
        WatchOutcome::RollbackBlocked { .. }
    ));
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(watch.state, RollbackWatchState::RollbackBlocked);
    assert_eq!(watch.reason.as_deref(), Some("failed_check"));
    assert_eq!(w.live_id(app).await, Some(v2.id));
    let issue = watch.issue_plan.expect("the plan of the issue");
    assert_eq!(issue["kind"], "left_live");
    assert!(
        issue["reason"]
            .as_str()
            .unwrap()
            .contains("one visitor alone")
    );
}

/// Releases v1 and v2 of a new app and starts an instance that the slot of v2 names: one of v2
/// (`own`) or one of v1.
async fn slot_of_v2_names(w: &World, own: bool) -> (NodeId, DeploymentRow, InstanceId) {
    let app = w.app("foreign-slot").await;
    let v1 = w.proven_node(app).await;
    let v2 = w
        .release_node22_live(app, Some(v1.id), "v2", 0, json!([]))
        .await;
    let of = if own { &v2 } else { &v1 };
    let digest = OciDigest::parse(of.image_digest.as_deref().unwrap()).unwrap();
    let spec = WorkloadSpec {
        identity: WorkloadIdentity {
            tenant: w.team.id,
            app,
            deployment: of.id,
            environment: RuntimeEnv::Live,
        },
        kind: WorkloadKind::Service(ServiceSpec {
            port: 3000,
            health: None,
            idle_timeout: None,
        }),
        image: ImageRef::Oci(digest),
        command: command(&[Step::Serve]),
        env: Vec::new(),
        previous_secrets: Vec::new(),
        workload_token: SecretValue::new("tok"),
        limits: Limits {
            cpu_millis: 250,
            memory_bytes: 128 * 1024 * 1024,
            disk_bytes: 64 * 1024 * 1024,
        },
        routes: Vec::new(),
        egress_allow: None,
    };
    let inst = w.driver.start(spec).await.unwrap().id;
    w.s.apps
        .store()
        .put_sandbox_instance(w.team.id, v2.id, Environment::Live, inst.0, None)
        .await
        .unwrap();
    (app, v2, inst)
}

/// Card LR-4: the rollback stops the broken instance, but never one of another deployment that the
/// slot names.
#[tokio::test]
async fn a_rollback_stops_only_an_instance_of_its_deployment() {
    for own in [true, false] {
        let w = world().await;
        let (app, v2, inst) = slot_of_v2_names(&w, own).await;
        w.record(app, v2.id, crate::now(), 60, 30, 25, 10).await;
        let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
            .await
            .unwrap();
        assert_eq!(round.rolled_back, 1);
        let st = w.driver.status(w.team.id, inst).await.unwrap();
        let want = if own {
            InstanceState::Stopped
        } else {
            InstanceState::Running
        };
        assert_eq!(st.state, want);
    }
}

/// Card LR-4: while the runtime does not say whose instance the slot names, the rollback stops
/// nothing. The sweep does it later.
#[tokio::test]
async fn a_rollback_stops_no_instance_that_it_could_not_check() {
    let w = world().await;
    let (_, v2, inst) = slot_of_v2_names(&w, true).await;
    let watch =
        w.s.apps
            .store()
            .get_rollback_watch(w.team.id, v2.id)
            .await
            .unwrap()
            .unwrap();
    for (fails, want) in [
        (true, InstanceState::Running),
        (false, InstanceState::Stopped),
    ] {
        w.flaky
            .fail_status
            .store(fails, std::sync::atomic::Ordering::SeqCst);
        stop_broken_instance(&w.s, &watch).await;
        let st = w.driver.status(w.team.id, inst).await.unwrap();
        assert_eq!(st.state, want, "fails: {fails}");
    }
}

/// Card SANDBOX-2: a crashed instance is replaced at the next request, long before the watcher
/// looks. The watch can still count the exit. Neither kind of exit triggers a release.
#[tokio::test]
async fn a_replaced_crash_cannot_release() {
    for crash in [true, false] {
        let w = world().await;
        let app = w.app("replaced-crash").await;
        let v1 = w.proven_node(app).await;
        let v2 = w
            .release_node22_live(app, Some(v1.id), "v2", 0, json!([]))
            .await;
        let digest = OciDigest::parse(v2.image_digest.as_deref().unwrap()).unwrap();
        let spec = |step: Step| WorkloadSpec {
            identity: WorkloadIdentity {
                tenant: w.team.id,
                app,
                deployment: v2.id,
                environment: RuntimeEnv::Live,
            },
            kind: WorkloadKind::Service(ServiceSpec {
                port: 3000,
                health: None,
                idle_timeout: None,
            }),
            image: ImageRef::Oci(digest.clone()),
            command: command(&[step]),
            env: Vec::new(),
            previous_secrets: Vec::new(),
            workload_token: SecretValue::new("tok"),
            limits: Limits {
                cpu_millis: 250,
                memory_bytes: 128 * 1024 * 1024,
                disk_bytes: 64 * 1024 * 1024,
            },
            routes: Vec::new(),
            egress_allow: None,
        };
        let store = w.s.apps.store();
        let ended = w.driver.start(spec(Step::Exit(1))).await.unwrap();
        store
            .put_sandbox_instance(w.team.id, v2.id, Environment::Live, ended.id.0, None)
            .await
            .unwrap();
        for _ in 0..100 {
            let st = w.driver.status(w.team.id, ended.id).await.unwrap();
            if matches!(st.state, InstanceState::Exited(_)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // What the sandbox directory does at the next request.
        assert!(
            store
                .admit_sandbox_restart(
                    w.team.id,
                    v2.id,
                    Environment::Live,
                    ended.id.0,
                    crash,
                    store::RestartPolicy::default(),
                )
                .await
                .unwrap()
        );
        let healthy = w.driver.start(spec(Step::Serve)).await.unwrap();
        store
            .put_sandbox_instance(w.team.id, v2.id, Environment::Live, healthy.id.0, None)
            .await
            .unwrap();
        let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
            .await
            .unwrap();
        assert_eq!(round.still_watching, 1);
        assert_eq!(w.live_id(app).await, Some(v2.id));

        // At the end of the window the replacement runs: the crash was counted once and is no
        // problem any more, so the release is proven and no issue opens. Else one visitor's
        // crash after each publish leaves the app without a proven release.
        let watch = w.watch_of(v2.id).await;
        assert_eq!(watch.crash_count, i32::from(crash));
        assert_eq!(
            evaluate_watch(
                &w.s,
                &watch,
                &AutoRollbackConfig::default(),
                watch.watch_until
            )
            .await
            .unwrap(),
            WatchOutcome::Passed
        );
        let watch = w.watch_of(v2.id).await;
        assert_eq!(watch.state, RollbackWatchState::Passed);
        assert_eq!(watch.reason.as_deref(), Some(PASSED_CLEAN));
        assert_eq!(watch.crash_count, i32::from(crash));
        assert!(watch.issue_plan.is_none());
        assert!(watch.issue_node_id.is_none());
    }
}

/// The driver forgets an ended instance after a while, and then the sweep clears the slot too.
/// An app that nobody opened since its crash is still down at the end of the window.
#[tokio::test]
async fn a_crash_that_the_driver_forgot_still_counts_at_the_end() {
    for cleared in [false, true] {
        let w = world().await;
        let app = w.app("forgotten-crash").await;
        let v1 = w.proven_node(app).await;
        let v2 = w
            .release_node22_live(app, Some(v1.id), "v2", 0, json!([]))
            .await;
        let store = w.s.apps.store();
        // An ID that the driver does not know, counted by an earlier tick.
        let gone = Uuid::now_v7();
        store
            .put_sandbox_instance(w.team.id, v2.id, Environment::Live, gone, None)
            .await
            .unwrap();
        let mut watch = w.watch_of(v2.id).await;
        count_crash(&w.s, &mut watch, gone).await.unwrap();
        if cleared {
            assert!(
                store
                    .clear_sandbox_instance(w.team.id, v2.id, Environment::Live, gone)
                    .await
                    .unwrap()
            );
        }
        let watch = w.watch_of(v2.id).await;
        assert_eq!(watch.crash_count, 1);
        assert!(matches!(
            evaluate_watch(
                &w.s,
                &watch,
                &AutoRollbackConfig::default(),
                watch.watch_until
            )
            .await
            .unwrap(),
            WatchOutcome::RollbackBlocked { .. }
        ));
        let watch = w.watch_of(v2.id).await;
        assert_eq!(watch.state, RollbackWatchState::RollbackBlocked);
        assert_eq!(watch.reason.as_deref(), Some("failed_check"));
        assert_eq!(w.live_id(app).await, Some(v2.id));
    }
}

#[tokio::test]
async fn live_health_and_stops_cannot_release() {
    let w = world().await;
    let app = w.app("unhealthy-node").await;
    let v1 = w.proven_node(app).await;
    let v2 = w
        .release_node22_live(app, Some(v1.id), "v2", 0, json!([]))
        .await;

    let digest = OciDigest::parse(v2.image_digest.as_deref().unwrap()).unwrap();
    let spec = WorkloadSpec {
        identity: WorkloadIdentity {
            tenant: w.team.id,
            app,
            deployment: v2.id,
            environment: RuntimeEnv::Live,
        },
        kind: WorkloadKind::Service(ServiceSpec {
            port: 3000,
            health: Some(HealthCheck {
                path: "/health".into(),
                interval: Duration::from_millis(10),
                failure_threshold: 2,
            }),
            idle_timeout: None,
        }),
        image: ImageRef::Oci(digest),
        command: command(&[Step::Unhealthy]),
        env: Vec::new(),
        previous_secrets: Vec::new(),
        workload_token: SecretValue::new("tok"),
        limits: Limits {
            cpu_millis: 250,
            memory_bytes: 128 * 1024 * 1024,
            disk_bytes: 64 * 1024 * 1024,
        },
        routes: Vec::new(),
        egress_allow: None,
    };
    let inst = w.driver.start(spec).await.unwrap();
    w.s.apps
        .store()
        .put_sandbox_instance(w.team.id, v2.id, Environment::Live, inst.id.0, None)
        .await
        .unwrap();

    for _ in 0..100 {
        let st = w.driver.status(w.team.id, inst.id).await.unwrap();
        if st.health == Health::Unhealthy {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.still_watching, 1);
    assert_eq!(w.live_id(app).await, Some(v2.id));
    // Still unhealthy at the end of the window: it stays live and is not proven.
    let watch = w.watch_of(v2.id).await;
    evaluate_watch(
        &w.s,
        &watch,
        &AutoRollbackConfig::default(),
        watch.watch_until,
    )
    .await
    .unwrap();
    let watch = w.watch_of(v2.id).await;
    assert_eq!(watch.state, RollbackWatchState::RollbackBlocked);
    assert_eq!(watch.reason.as_deref(), Some("failed_check"));
    assert_eq!(w.live_id(app).await, Some(v2.id));

    // Verify a stopped live sandbox does NOT roll back.
    let app2 = w.app("stopped-node").await;
    let a1 = w.release_node22_live(app2, None, "v1", 0, json!([])).await;
    let a2 = w
        .release_node22_live(app2, Some(a1.id), "v2", 0, json!([]))
        .await;
    let digest2 = OciDigest::parse(a2.image_digest.as_deref().unwrap()).unwrap();
    let inst2 = w
        .driver
        .start(WorkloadSpec {
            identity: WorkloadIdentity {
                tenant: w.team.id,
                app: app2,
                deployment: a2.id,
                environment: RuntimeEnv::Live,
            },
            kind: WorkloadKind::Service(ServiceSpec {
                port: 3000,
                health: None,
                idle_timeout: None,
            }),
            image: ImageRef::Oci(digest2),
            command: command(&[Step::Serve]),
            env: Vec::new(),
            previous_secrets: Vec::new(),
            workload_token: SecretValue::new("tok"),
            limits: Limits {
                cpu_millis: 250,
                memory_bytes: 128 * 1024 * 1024,
                disk_bytes: 64 * 1024 * 1024,
            },
            routes: Vec::new(),
            egress_allow: None,
        })
        .await
        .unwrap();
    w.driver.stop(w.team.id, inst2.id).await.unwrap();
    w.s.apps
        .store()
        .put_sandbox_instance(w.team.id, a2.id, Environment::Live, inst2.id.0, None)
        .await
        .unwrap();
    let round2 = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round2.rolled_back, 0);
    assert_eq!(w.live_id(app2).await, Some(a2.id));
}

#[tokio::test]
async fn deployment_with_migrations_does_not_auto_roll_back_and_opens_issue() {
    let w = world().await;
    let app = w.app("migrated").await;
    let v1 = w.proven_node(app).await;
    let db_id = Uuid::now_v7();
    let v2 = w
        .release_node22_live(
            app,
            Some(v1.id),
            "v2",
            1,
            json!([{
                "database_id": db_id,
                "name": "0001_add_orders.sql",
                "status": "applied",
            }]),
        )
        .await;

    // Trigger a 5xx burst on v2.
    assert_eq!(w.record(app, v2.id, crate::now(), 30, 20, 10, 10).await, 1);

    let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 0);
    assert_eq!(round.migration_blocked, 1);

    // Live stays on v2 (never undo a migration automatically), no `app.rolled_back` entry.
    assert_eq!(w.live_id(app).await, Some(v2.id));
    assert!(w.rolled_back_entries(app).await.is_empty());

    // Watch is resolved as `migration_blocked` and an issue was opened with actor "the app".
    let watch =
        w.s.apps
            .store()
            .get_rollback_watch(w.team.id, v2.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(watch.state, RollbackWatchState::MigrationBlocked);
    let issue_id = watch.issue_node_id.expect("migration-blocked issue opened");
    let issue = w.s.issues.get(&w.s, &w.o(), issue_id).await.unwrap();
    assert_eq!(issue.content.source, IssueSource::Monitoring);
    assert_eq!(issue.node.created_by.actor.kind, PrincipalKind::App);
    assert_eq!(issue.node.created_by.actor.id, PrincipalId(app.0));
    assert!(issue.content.body.contains("0001_add_orders.sql"));
    assert!(issue.content.body.contains("force: true"));

    // Subsequent ticks do not re-trigger or spam issues.
    let round2 = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round2.checked, 0);
}

/// Review finding 1: one visitor's burst after a publish (a route that fails in both versions,
/// slow GETs) is one visitor with an error, so it never rolls back however many requests fail.
#[tokio::test]
async fn one_visitors_burst_never_rolls_back() {
    let w = world().await;
    let app = w.app("burst").await;
    let _v1 = w.publish_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    // One person and the anonymous visitors (one visitor together): 20,000 failed requests.
    let stored =
        w.s.apps
            .store()
            .record_gateway_metrics(
                w.team.id,
                &[GatewayMetricSlot {
                    tenant_id: w.team.id,
                    app_node_id: app,
                    deployment_id: v2.id,
                    gateway_id: Uuid::now_v7(),
                    slot_at: crate::now(),
                    requests: 20_000,
                    upstream_5xx: 15_000,
                    gateway_5xx: 5_000,
                    sources: 1,
                    error_sources: 1,
                    anonymous: true,
                    anonymous_error: true,
                    people: 1,
                    error_people: 1,
                }],
                crate::now(),
            )
            .await
            .unwrap();
    assert_eq!(stored, 1);
    let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 0, "{round:?}");
    assert_eq!(round.still_watching, 1, "{round:?}");
    assert_eq!(w.live_id(app).await, Some(v2.id));
}

/// Review finding 2: the platform's own stop of a live instance (here the run timeout,
/// `Exited(TimedOut)`) does not increase the watch's crash count.
#[tokio::test]
async fn platform_stops_never_count_as_crashes() {
    let w = world().await;
    let app = w.app("stopped-by-platform").await;
    let v1 = w.proven_node(app).await;
    let v2 = w
        .release_node22_live(app, Some(v1.id), "v2", 0, json!([]))
        .await;
    let digest = OciDigest::parse(v2.image_digest.as_deref().unwrap()).unwrap();
    // The memory driver ends a run that passes its timeout with `Exited(TimedOut)`, as the
    // real driver does for the platform's run timeout.
    let inst = w
        .driver
        .start(WorkloadSpec {
            identity: WorkloadIdentity {
                tenant: w.team.id,
                app,
                deployment: v2.id,
                environment: RuntimeEnv::Live,
            },
            kind: WorkloadKind::Job(JobSpec {
                timeout: Duration::from_millis(20),
            }),
            image: ImageRef::Oci(digest),
            command: command(&[Step::Sleep(Duration::from_secs(5))]),
            env: Vec::new(),
            previous_secrets: Vec::new(),
            workload_token: SecretValue::new("tok"),
            limits: Limits {
                cpu_millis: 250,
                memory_bytes: 128 * 1024 * 1024,
                disk_bytes: 64 * 1024 * 1024,
            },
            routes: Vec::new(),
            egress_allow: None,
        })
        .await
        .unwrap();
    w.s.apps
        .store()
        .put_sandbox_instance(w.team.id, v2.id, Environment::Live, inst.id.0, None)
        .await
        .unwrap();
    let mut exited = None;
    for _ in 0..200 {
        let st = w.driver.status(w.team.id, inst.id).await.unwrap();
        if let InstanceState::Exited(e) = st.state {
            exited = Some(e);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(exited.map(|e| e.reason), Some(ExitReason::TimedOut));

    let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 0, "{round:?}");
    assert_eq!(round.still_watching, 1, "{round:?}");
    assert_eq!(w.live_id(app).await, Some(v2.id));
    let watch =
        w.s.apps
            .store()
            .get_rollback_watch(w.team.id, v2.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(watch.crash_count, 0);
}

/// Review finding 6 and Kimi findings 4 and 5: a failed try waits longer each time (the
/// watcher leaves it alone meanwhile), and after one more window past its end the watcher gives
/// up with `rollback_blocked` and an issue instead of trying forever or passing.
#[tokio::test]
async fn failed_tries_back_off_and_then_give_up_with_an_issue() {
    let w = world().await;
    let app = w.app("flaky").await;
    let _v1 = w.publish_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    let store = w.s.apps.store();
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    let failure = Error::Internal("the runtime could not be read (unavailable)".into());

    let now = crate::now();
    assert!(!after_failure(&w.s, &watch, &failure, now).await.unwrap());
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(watch.attempts, 1);
    assert_eq!(watch.state, RollbackWatchState::Watching);
    let wr = &w;
    let v2_id = v2.id;
    let due = |at| async move {
        wr.s.apps
            .store()
            .list_active_rollback_watches(at, 100, 100)
            .await
            .unwrap()
            .iter()
            .any(|x| x.deployment_id == v2_id)
    };
    assert!(!due(now).await, "left alone until its next try");
    assert!(due(now + RETRY_DELAY).await);

    // The second failure waits twice as long.
    assert!(!after_failure(&w.s, &watch, &failure, now).await.unwrap());
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(watch.attempts, 2);
    assert!(!due(now + RETRY_DELAY).await);
    assert!(due(now + RETRY_DELAY * 2).await);

    // Past the deadline: given up, with an issue that asks a person to look.
    let late = watch.watch_until + ROLLBACK_WATCH_WINDOW + time::Duration::seconds(1);
    assert!(after_failure(&w.s, &watch, &failure, late).await.unwrap());
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(watch.state, RollbackWatchState::RollbackBlocked);
    assert!(
        watch
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("gave up"))
    );
    let issue_id = watch.issue_node_id.expect("an issue");
    let issue = w.s.issues.get(&w.s, &w.o(), issue_id).await.unwrap();
    assert!(issue.content.title.contains("stopped watching"));
    assert_eq!(issue.node.created_by.actor.kind, PrincipalKind::App);
    assert_eq!(w.live_id(app).await, Some(v2.id));
}

/// Kimi finding 1: a person who turns the automatic rollback off before the release wins,
/// also when the watcher already decided to roll back.
#[tokio::test]
async fn turning_the_setting_off_before_the_release_wins() {
    let w = world().await;
    let app = w.app("opt-out-race").await;
    let v1 = w.proven_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    // The watcher read the app while the setting was on.
    let app_row =
        w.s.apps
            .store()
            .get_app(w.team.id, app)
            .await
            .unwrap()
            .unwrap();
    assert!(app_row.settings.auto_rollback.enabled);
    let prev =
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, v1.id)
            .await
            .unwrap()
            .unwrap();
    w.s.apps
        .update_settings(
            &w.o(),
            app,
            SettingsInput {
                auto_rollback: Some(RollbackInput {
                    enabled: Some(false),
                    error_rate_factor: None,
                }),
                ..SettingsInput::default()
            },
            None,
        )
        .await
        .unwrap();
    let e =
        w.s.apps
            .go_live_as(
                &app_actor_context(w.team.id, app),
                &app_row,
                &prev,
                ReleaseKind::Rollback,
                prev.version_id,
                None,
                false,
                Some(RollbackDetails {
                    reason: RollbackReason::ErrorRate,
                    error_rate_before: Some(0.0),
                    error_rate_after: Some(0.5),
                    claim: None,
                }),
                0,
            )
            .await
            .unwrap_err();
    match e {
        Error::Api(a) => assert_eq!(a.hint.as_deref(), Some("auto_rollback_disabled")),
        other => panic!("{other:?}"),
    }
    assert_eq!(w.live_id(app).await, Some(v2.id));
    assert!(w.rolled_back_entries(app).await.is_empty());
}

/// Review of round 2, finding 2 (Kimi finding 2): the same three people counted by three
/// gateway replicas are three visitors, not nine, so they never reach the floor of five.
#[tokio::test]
async fn people_counted_by_several_gateways_count_once() {
    let w = world().await;
    let app = w.app("replicas").await;
    let _v1 = w.proven_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    for _ in 0..3 {
        // `record` sends each slot from a new gateway process.
        assert_eq!(w.record(app, v2.id, crate::now(), 30, 30, 3, 3).await, 1);
    }
    let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 0, "{round:?}");
    assert_eq!(round.still_watching, 1, "{round:?}");
    assert_eq!(w.live_id(app).await, Some(v2.id));
    // Five people at one gateway fire.
    assert_eq!(w.record(app, v2.id, crate::now(), 10, 10, 5, 5).await, 1);
    let round = evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    assert_eq!(round.rolled_back, 1, "{round:?}");
}

/// Kimi round 2, finding 3: the counts of a slot of the window that the core receives after
/// the window ended never count, so requests after the window can never roll back.
#[tokio::test]
async fn counts_received_after_the_window_never_roll_back() {
    let w = world().await;
    let app = w.app("late-counts").await;
    let _v1 = w.publish_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    let store = w.s.apps.store();
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    let slot = GatewayMetricSlot {
        tenant_id: w.team.id,
        app_node_id: app,
        deployment_id: v2.id,
        gateway_id: Uuid::now_v7(),
        slot_at: watch.published_at,
        requests: 50,
        upstream_5xx: 50,
        gateway_5xx: 0,
        sources: 10,
        error_sources: 10,
        anonymous: false,
        anonymous_error: false,
        people: 10,
        error_people: 10,
    };
    let after_window = watch.watch_until + time::Duration::seconds(3);
    assert_eq!(
        store
            .record_gateway_metrics(w.team.id, &[slot], after_window)
            .await
            .unwrap(),
        0
    );
    let outcome = evaluate_watch(&w.s, &watch, &AutoRollbackConfig::default(), after_window)
        .await
        .unwrap();
    assert_eq!(outcome, WatchOutcome::Passed);
    assert_eq!(w.live_id(app).await, Some(v2.id));
}

/// Kimi round 2, finding 4: when the runtime cannot be read, a sandbox watch never passes,
/// however late the evaluation is; the watcher tries again and then gives up with an issue.
#[tokio::test]
async fn a_sandbox_watch_never_passes_without_a_runtime_reading() {
    let w = world().await;
    let app = w.app("unreadable").await;
    let v1 = w.proven_node(app).await;
    let v2 = w
        .release_node22_live(app, Some(v1.id), "v2", 0, json!([]))
        .await;
    let store = w.s.apps.store();
    store
        .put_sandbox_instance(w.team.id, v2.id, Environment::Live, Uuid::now_v7(), None)
        .await
        .unwrap();
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    w.flaky
        .fail_status
        .store(true, std::sync::atomic::Ordering::SeqCst);
    for late in [
        time::Duration::seconds(1),
        time::Duration::minutes(2),
        time::Duration::minutes(10),
    ] {
        let at = watch.watch_until + late;
        let e = evaluate_watch(&w.s, &watch, &AutoRollbackConfig::default(), at).await;
        assert!(e.is_err(), "{late}: {e:?}");
        assert!(
            !after_failure(&w.s, &watch, &e.unwrap_err(), at)
                .await
                .unwrap()
        );
    }
    assert_eq!(
        store
            .get_rollback_watch(w.team.id, v2.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        RollbackWatchState::Watching
    );
    // Past the deadline: given up with an issue, never passed.
    let at = watch.watch_until + ROLLBACK_WATCH_WINDOW + time::Duration::seconds(1);
    let e = evaluate_watch(&w.s, &watch, &AutoRollbackConfig::default(), at)
        .await
        .unwrap_err();
    assert!(after_failure(&w.s, &watch, &e, at).await.unwrap());
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(watch.state, RollbackWatchState::RollbackBlocked);
    assert!(watch.issue_node_id.is_some());
    assert_eq!(w.live_id(app).await, Some(v2.id));
}

/// Kimi round 2, finding 6: a watch resolved without its issue (the first try failed) gets the
/// issue on a later tick, once, linked to the watch.
#[tokio::test]
async fn a_missing_issue_is_opened_on_a_later_tick() {
    let w = world().await;
    let app = w.app("lost-issue").await;
    let _v1 = w.publish_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    let store = w.s.apps.store();
    let resolved_at = crate::now() - ISSUE_RETRY_AFTER - time::Duration::seconds(5);
    assert!(
        store
            .resolve_rollback_watch(
                w.team.id,
                v2.id,
                None,
                RollbackWatchState::RollbackBlocked,
                resolved_at,
                Some("conflict: the previous release did not start"),
                None,
                None,
            )
            .await
            .unwrap()
    );
    evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    let issue_id = watch.issue_node_id.expect("the issue on a later tick");
    let issue = w.s.issues.get(&w.s, &w.o(), issue_id).await.unwrap();
    assert!(issue.content.title.contains("could not complete"));
    assert!(issue.content.body.contains("did not start"));
    assert_eq!(issue.node.created_by.actor.kind, PrincipalKind::App);
    // Not again: the watch has its issue now.
    let later = crate::now() + time::Duration::hours(1);
    assert!(
        store
            .claim_rollback_issue_retries(
                crate::now() - ISSUE_RETRY_WINDOW,
                crate::now(),
                later,
                100,
                100
            )
            .await
            .unwrap()
            .is_empty()
    );
}

/// Kimi round 3, finding 4: a later try at a lost issue tells what the first try would have
/// told: a watcher that gave up says it stopped watching (not that a rollback failed), and a
/// migration-blocked issue keeps the migration names. Kimi round 3, finding 2: rows that can
/// never get an issue back off and never keep another workspace's issue out.
#[tokio::test]
async fn a_later_try_opens_the_issue_the_first_try_planned() {
    let w = world().await;
    let store = w.s.apps.store();
    let resolved_at = crate::now() - ISSUE_RETRY_AFTER - time::Duration::seconds(5);
    let mut watches = Vec::new();
    for name in ["gave-up", "migrated"] {
        let app = w.app(name).await;
        let _v1 = w
            .publish_static(app, &format!("{name}-v1"), "<h1>v1</h1>")
            .await;
        let v2 = w
            .publish_static(app, &format!("{name}-v2"), "<h1>v2</h1>")
            .await;
        watches.push(
            store
                .get_rollback_watch(w.team.id, v2.id)
                .await
                .unwrap()
                .unwrap(),
        );
    }
    let gave_up_reason = "the watcher gave up after 9 tries (a server error)";
    IssuePlan::new(
        IssueKind::GaveUp {
            reason: gave_up_reason,
        },
        None,
        &watches[0],
    )
    .store(&w.s, &watches[0])
    .await
    .unwrap();
    let crossed = [json!({"name": "0002_add_orders_total"})];
    IssuePlan::new(
        IssueKind::MigrationBlocked {
            crossed: &crossed,
            migrations_applied: 1,
        },
        None,
        &watches[1],
    )
    .store(&w.s, &watches[1])
    .await
    .unwrap();
    for (watch, state, reason) in [
        (
            &watches[0],
            RollbackWatchState::RollbackBlocked,
            gave_up_reason,
        ),
        (
            &watches[1],
            RollbackWatchState::MigrationBlocked,
            "the share of visitors rose",
        ),
    ] {
        assert!(
            store
                .resolve_rollback_watch(
                    w.team.id,
                    watch.deployment_id,
                    watch.claim_token,
                    state,
                    resolved_at,
                    Some(reason),
                    None,
                    None,
                )
                .await
                .unwrap()
        );
    }
    // One workspace gets at most two retries per tick; both are this workspace's.
    evaluate_once(&w.s, &AutoRollbackConfig::default())
        .await
        .unwrap();
    let wr = &w;
    let issue_of = |d: Uuid| async move {
        let watch =
            wr.s.apps
                .store()
                .get_rollback_watch(wr.team.id, d)
                .await
                .unwrap()
                .unwrap();
        let id = watch.issue_node_id.expect("an issue on a later tick");
        wr.s.issues.get(&wr.s, &wr.o(), id).await.unwrap().content
    };
    let gave_up = issue_of(watches[0].deployment_id).await;
    assert!(
        gave_up.title.contains("stopped watching"),
        "{}",
        gave_up.title
    );
    assert!(gave_up.body.contains("gave up after 9 tries"));
    let migrated = issue_of(watches[1].deployment_id).await;
    assert!(
        migrated.title.contains("migrations applied"),
        "{}",
        migrated.title
    );
    assert!(migrated.body.contains("0002_add_orders_total"));
}

/// Kimi round 4, finding 4: a tick that stalled past its claim and wakes up after another tick
/// took the watch neither rolls back nor records anything: the other tick decides.
#[tokio::test]
async fn a_tick_whose_claim_ran_out_never_rolls_back() {
    let w = world().await;
    let app = w.app("stalled").await;
    let v1 = w.proven_static(app, "v1", "<h1>v1</h1>").await;
    let now = crate::now();
    w.record(app, v1.id, now - time::Duration::minutes(5), 400, 0, 100, 0)
        .await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    // 10 of 25 visitors get server errors: a rollback is due.
    w.record(app, v2.id, crate::now(), 60, 30, 25, 10).await;

    let store = w.s.apps.store();
    let now = crate::now();
    let claim = |at: OffsetDateTime| {
        let store = store.clone();
        async move {
            store
                .claim_rollback_watches(
                    at,
                    at + WATCH_LEASE,
                    MAX_WATCHES_PER_TENANT_PER_TICK,
                    MAX_WATCHES_PER_TICK,
                )
                .await
                .unwrap()
                .into_iter()
                .find(|x| x.deployment_id == v2.id)
                .expect("claimed")
        }
    };
    let stalled = claim(now).await;
    let taken_over = claim(now + WATCH_LEASE).await;
    assert_ne!(stalled.claim_token, taken_over.claim_token);

    let outcome = evaluate_watch(&w.s, &stalled, &AutoRollbackConfig::default(), now)
        .await
        .unwrap();
    assert!(matches!(outcome, WatchOutcome::Superseded), "{outcome:?}");
    assert_eq!(
        w.live_id(app).await,
        Some(v2.id),
        "the stalled tick rolled back"
    );
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(watch.state, RollbackWatchState::Watching);
    assert_eq!(watch.claim_token, taken_over.claim_token);
    assert_eq!(watch.issue_plan, None);

    // The tick that holds the claim rolls back.
    let outcome = evaluate_watch(&w.s, &taken_over, &AutoRollbackConfig::default(), now)
        .await
        .unwrap();
    assert!(
        matches!(outcome, WatchOutcome::RolledBack { .. }),
        "{outcome:?}"
    );
    assert_ne!(w.live_id(app).await, Some(v2.id));
}

/// Kimi round 5: a tick that passed its own check of the claim, then stalled while another
/// tick took the watch over (and maybe resolved it), cannot roll back: the release itself
/// checks, under its locks, that the watch still watches and still holds the deciding tick's
/// claim. The tick that holds the claim can.
#[tokio::test]
async fn the_release_refuses_a_tick_whose_claim_ran_out() {
    let w = world().await;
    let app = w.app("late-release").await;
    let v1 = w.proven_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    let store = w.s.apps.store();
    let app_row = store.get_app(w.team.id, app).await.unwrap().unwrap();
    let prev = store
        .get_deployment(w.team.id, app, v1.id)
        .await
        .unwrap()
        .unwrap();
    let now = crate::now();
    let claim = |at: OffsetDateTime| {
        let store = store.clone();
        async move {
            store
                .claim_rollback_watches(
                    at,
                    at + WATCH_LEASE,
                    MAX_WATCHES_PER_TENANT_PER_TICK,
                    MAX_WATCHES_PER_TICK,
                )
                .await
                .unwrap()
                .into_iter()
                .find(|x| x.deployment_id == v2.id)
                .expect("claimed")
        }
    };
    let release = |claim: Option<Uuid>| {
        let (w, app_row, prev) = (&w, &app_row, &prev);
        async move {
            w.s.apps
                .go_live_as(
                    &app_actor_context(w.team.id, app),
                    app_row,
                    prev,
                    ReleaseKind::Rollback,
                    prev.version_id,
                    None,
                    false,
                    Some(RollbackDetails {
                        reason: RollbackReason::FailedCheck,
                        error_rate_before: None,
                        error_rate_after: None,
                        claim,
                    }),
                    0,
                )
                .await
        }
    };
    let lost = |r: Result<_>| match r {
        Err(Error::Api(a)) => assert_eq!(a.hint.as_deref(), Some(store::AUTO_ROLLBACK_CLAIM_LOST)),
        Err(e) => panic!("{e:?}"),
        Ok(_) => panic!("the release went through"),
    };
    let stalled = claim(now).await;
    let taken_over = claim(now + WATCH_LEASE).await;
    // The stalled tick, after its own check, reaches the release: refused.
    lost(release(stalled.claim_token).await);
    lost(release(None).await);
    assert_eq!(w.live_id(app).await, Some(v2.id));
    // The other tick lets the watch pass: still refused, and the watch stays `passed`.
    assert!(
        store
            .resolve_rollback_watch(
                w.team.id,
                v2.id,
                taken_over.claim_token,
                RollbackWatchState::Passed,
                now,
                None,
                None,
                None,
            )
            .await
            .unwrap()
    );
    lost(release(stalled.claim_token).await);
    lost(release(taken_over.claim_token).await);
    assert_eq!(w.live_id(app).await, Some(v2.id));
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(watch.state, RollbackWatchState::Passed);
    assert!(w.rolled_back_entries(app).await.is_empty());
}

/// Kimi round 5: only a tick with a claim can hand it to the release.
#[tokio::test]
async fn the_release_takes_the_holder_of_the_claim() {
    let w = world().await;
    for (name, claimed) in [("holder", true), ("unclaimed", false)] {
        let app = w.app(name).await;
        let v1 = w
            .proven_static(app, &format!("{name}-v1"), "<h1>v1</h1>")
            .await;
        let v2 = w
            .publish_static(app, &format!("{name}-v2"), "<h1>v2</h1>")
            .await;
        let store = w.s.apps.store();
        let app_row = store.get_app(w.team.id, app).await.unwrap().unwrap();
        let prev = store
            .get_deployment(w.team.id, app, v1.id)
            .await
            .unwrap()
            .unwrap();
        let token = if claimed {
            let now = crate::now();
            store
                .claim_rollback_watches(
                    now,
                    now + WATCH_LEASE,
                    MAX_WATCHES_PER_TENANT_PER_TICK,
                    MAX_WATCHES_PER_TICK,
                )
                .await
                .unwrap()
                .into_iter()
                .find(|x| x.deployment_id == v2.id)
                .expect("claimed")
                .claim_token
        } else {
            None
        };
        let released =
            w.s.apps
                .go_live_as(
                    &app_actor_context(w.team.id, app),
                    &app_row,
                    &prev,
                    ReleaseKind::Rollback,
                    prev.version_id,
                    None,
                    false,
                    Some(RollbackDetails {
                        reason: RollbackReason::FailedCheck,
                        error_rate_before: None,
                        error_rate_after: None,
                        claim: token,
                    }),
                    0,
                )
                .await;
        if !claimed {
            assert_eq!(
                released.unwrap_err().to_api().hint.as_deref(),
                Some(store::AUTO_ROLLBACK_CLAIM_LOST)
            );
            continue;
        }
        let released = released.unwrap();
        assert_eq!(w.live_id(app).await, Some(released.deployment.id));
        assert_eq!(
            store
                .get_rollback_watch(w.team.id, v2.id)
                .await
                .unwrap()
                .unwrap()
                .state,
            RollbackWatchState::RolledBack
        );
    }
}

/// A live-release hook that, once armed, waits in the next release until it is opened.
struct ReleaseGate {
    armed: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
    open: tokio::sync::Notify,
}

impl ReleaseGate {
    fn armed() -> Arc<Self> {
        Arc::new(Self {
            armed: std::sync::atomic::AtomicBool::new(true),
            entered: tokio::sync::Notify::new(),
            open: tokio::sync::Notify::new(),
        })
    }
}

#[async_trait::async_trait]
impl crate::apps::deployments::LiveReleaseHook for ReleaseGate {
    async fn live_changed(
        &self,
        _tenant: TenantId,
        _app: NodeId,
        _before: Option<&Value>,
        _after: &Value,
        _actor: &Actor,
    ) -> Result<()> {
        if self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.entered.notify_one();
            self.open.notified().await;
        }
        Ok(())
    }
}

/// Kimi round 7, finding 2: while an automatic release runs (its hooks wait), no other tick
/// takes the watch, even after the deciding tick's claim ran out, and the deciding tick's own
/// late writes change nothing: the release holds the claim under a token of its own, so the
/// store never refuses it after it changed things. Before the fix another tick took the watch,
/// and the release was refused at its end (`auto_rollback_claim_lost`).
#[tokio::test]
async fn no_tick_takes_a_watch_while_its_automatic_release_runs() {
    let w = world().await;
    let app = w.app("held").await;
    let v1 = w.proven_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    let store = w.s.apps.store();
    let app_row = store.get_app(w.team.id, app).await.unwrap().unwrap();
    let prev = store
        .get_deployment(w.team.id, app, v1.id)
        .await
        .unwrap()
        .unwrap();
    let now = crate::now();
    let claim_at = |at: OffsetDateTime| {
        let store = store.clone();
        async move {
            store
                .claim_rollback_watches(
                    at,
                    at + WATCH_LEASE,
                    MAX_WATCHES_PER_TENANT_PER_TICK,
                    MAX_WATCHES_PER_TICK,
                )
                .await
                .unwrap()
                .into_iter()
                .find(|x| x.deployment_id == v2.id)
        }
    };
    let deciding = claim_at(now).await.expect("claimed");
    let gate = ReleaseGate::armed();
    w.s.apps.add_live_hook(gate.clone());
    let release = {
        let (s, tenant, token) = (w.s.clone(), w.team.id, deciding.claim_token);
        tokio::spawn(async move {
            s.apps
                .go_live_as(
                    &app_actor_context(tenant, app),
                    &app_row,
                    &prev,
                    ReleaseKind::Rollback,
                    prev.version_id,
                    None,
                    false,
                    Some(RollbackDetails {
                        reason: RollbackReason::FailedCheck,
                        error_rate_before: None,
                        error_rate_after: None,
                        claim: token,
                    }),
                    0,
                )
                .await
        })
    };
    gate.entered.notified().await;
    // The deciding tick's claim ran out: another tick finds nothing to take.
    assert!(
        claim_at(now + WATCH_LEASE + time::Duration::minutes(1))
            .await
            .is_none(),
        "another tick took the watch during the release"
    );
    // The deciding tick's own late writes change nothing.
    store
        .defer_rollback_watch(
            w.team.id,
            v2.id,
            deciding.claim_token,
            now + time::Duration::minutes(1),
        )
        .await
        .unwrap();
    assert!(
        !store
            .resolve_rollback_watch(
                w.team.id,
                v2.id,
                deciding.claim_token,
                RollbackWatchState::Passed,
                now,
                None,
                None,
                None,
            )
            .await
            .unwrap()
    );
    gate.open.notify_one();
    let released = release.await.unwrap().unwrap();
    assert_eq!(w.live_id(app).await, Some(released.deployment.id));
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(watch.state, RollbackWatchState::RolledBack);
    assert_eq!(w.rolled_back_entries(app).await.len(), 1);
}

/// Kimi round 7, finding 2: a failed automatic release hands the claim back to the deciding
/// tick, which then records the failure as before.
#[tokio::test]
async fn a_failed_automatic_release_hands_the_claim_back() {
    let w = world().await;
    let app = w.app("handed-back").await;
    let v1 = w.proven_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    let store = w.s.apps.store();
    let app_row = store.get_app(w.team.id, app).await.unwrap().unwrap();
    let prev = store
        .get_deployment(w.team.id, app, v1.id)
        .await
        .unwrap()
        .unwrap();
    let now = crate::now();
    let deciding = store
        .claim_rollback_watches(
            now,
            now + WATCH_LEASE,
            MAX_WATCHES_PER_TENANT_PER_TICK,
            MAX_WATCHES_PER_TICK,
        )
        .await
        .unwrap()
        .into_iter()
        .find(|x| x.deployment_id == v2.id)
        .expect("claimed");
    // A hook that refuses the release (after the claim was taken).
    struct Refuse;
    #[async_trait::async_trait]
    impl crate::apps::deployments::LiveReleaseHook for Refuse {
        async fn live_changed(
            &self,
            _: TenantId,
            _: NodeId,
            _: Option<&Value>,
            _: &Value,
            _: &Actor,
        ) -> Result<()> {
            Err(Error::Internal("the hook failed".into()))
        }
    }
    w.s.apps.add_live_hook(Arc::new(Refuse));
    let e =
        w.s.apps
            .go_live_as(
                &app_actor_context(w.team.id, app),
                &app_row,
                &prev,
                ReleaseKind::Rollback,
                prev.version_id,
                None,
                false,
                Some(RollbackDetails {
                    reason: RollbackReason::FailedCheck,
                    error_rate_before: None,
                    error_rate_after: None,
                    claim: deciding.claim_token,
                }),
                0,
            )
            .await;
    assert!(e.is_err());
    assert_eq!(w.live_id(app).await, Some(v2.id));
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(watch.state, RollbackWatchState::Watching);
    assert_eq!(watch.claim_token, deciding.claim_token);
    // The deciding tick records the failure with its own token.
    store
        .defer_rollback_watch(
            w.team.id,
            v2.id,
            deciding.claim_token,
            now + time::Duration::minutes(1),
        )
        .await
        .unwrap();
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((watch.attempts, watch.claim_token), (1, None));
}

/// Kimi round 7, finding 2: a tick that stops waiting for its evaluation (the evaluation's
/// timeout) never stops its automatic release half way: the release runs as a task of its own
/// and ends (here it commits). Before the fix the release stopped where it was, after the
/// starts, the hooks or the revocation of grants.
#[tokio::test]
async fn a_tick_that_stops_waiting_never_stops_its_release_half_way() {
    let w = world().await;
    let app = w.app("impatient").await;
    let v1 = w.proven_static(app, "v1", "<h1>v1</h1>").await;
    let now = crate::now();
    w.record(app, v1.id, now - time::Duration::minutes(5), 400, 0, 100, 0)
        .await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    // 10 of 25 visitors get server errors: a rollback is due.
    w.record(app, v2.id, crate::now(), 60, 30, 25, 10).await;
    let store = w.s.apps.store();
    let now = crate::now();
    let watch = store
        .claim_rollback_watches(
            now,
            now + WATCH_LEASE,
            MAX_WATCHES_PER_TENANT_PER_TICK,
            MAX_WATCHES_PER_TICK,
        )
        .await
        .unwrap()
        .into_iter()
        .find(|x| x.deployment_id == v2.id)
        .expect("claimed");
    let gate = ReleaseGate::armed();
    w.s.apps.add_live_hook(gate.clone());
    // The tick stops waiting while the release's hooks run.
    let cfg = AutoRollbackConfig::default();
    tokio::select! {
        r = evaluate_watch(&w.s, &watch, &cfg, now) => {
            panic!("the evaluation ended while its hook waits: {r:?}")
        }
        () = gate.entered.notified() => {}
    }
    // The tick records the failure as `check_one` does: nothing changes.
    let e = Error::Internal("the evaluation took too long".into());
    assert!(!after_failure(&w.s, &watch, &e, now).await.unwrap());
    gate.open.notify_one();
    let mut live = w.live_id(app).await;
    for _ in 0..100 {
        if live != Some(v2.id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        live = w.live_id(app).await;
    }
    assert_ne!(live, Some(v2.id), "the release stopped half way");
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(watch.state, RollbackWatchState::RolledBack);
    assert_eq!(watch.attempts, 0);
    assert_eq!(w.rolled_back_entries(app).await.len(), 1);
}

/// A live hook that waits until the test opens it, then fails the release.
struct FailingGate {
    entered: tokio::sync::Notify,
    open: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl crate::apps::deployments::LiveReleaseHook for FailingGate {
    async fn live_changed(
        &self,
        _tenant: TenantId,
        _app: NodeId,
        _before: Option<&Value>,
        _after: &Value,
        _actor: &Actor,
    ) -> Result<()> {
        self.entered.notify_one();
        self.open.notified().await;
        Err(Error::Internal("the hook failed late".into()))
    }
}

/// Review of round 7, change 1: an automatic release that still runs when the tick stops
/// waiting for it, and then fails, is recorded by its own task: the try counts and the watch
/// backs off, and past one more window the watcher stops (`rollback_blocked` with an issue).
/// Before the fix nothing recorded it (the tick's fenced writes changed nothing while the
/// release held the claim, and the release handed the claim back with no try counted), so the
/// watcher started the same release again about every 6 minutes without end.
#[tokio::test]
async fn a_release_that_fails_after_the_tick_stopped_waiting_is_counted() {
    let w = world().await;
    let app = w.app("slow-failure").await;
    let v1 = w.proven_static(app, "v1", "<h1>v1</h1>").await;
    let now = crate::now();
    w.record(app, v1.id, now - time::Duration::minutes(5), 400, 0, 100, 0)
        .await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    // 10 of 25 visitors get server errors: a rollback is due.
    w.record(app, v2.id, crate::now(), 60, 30, 25, 10).await;
    let store = w.s.apps.store();
    let gate = Arc::new(FailingGate {
        entered: tokio::sync::Notify::new(),
        open: tokio::sync::Notify::new(),
    });
    w.s.apps.add_live_hook(gate.clone());
    let cfg = AutoRollbackConfig::default();
    let claim = |at: OffsetDateTime| {
        let store = store.clone();
        async move {
            store
                .claim_rollback_watches(
                    at,
                    at + WATCH_LEASE,
                    MAX_WATCHES_PER_TENANT_PER_TICK,
                    MAX_WATCHES_PER_TICK,
                )
                .await
                .unwrap()
                .into_iter()
                .find(|x| x.deployment_id == v2.id)
        }
    };
    let read = || {
        let store = store.clone();
        let tenant = w.team.id;
        async move {
            store
                .get_rollback_watch(tenant, v2.id)
                .await
                .unwrap()
                .unwrap()
        }
    };
    // The tick stops waiting at once; the release runs on and fails afterwards.
    let run_late_failure = |watch: RollbackWatch, at: OffsetDateTime| {
        let (w, gate, cfg) = (&w, gate.clone(), cfg);
        async move {
            let checked = check_one_within(&w.s, &watch, &cfg, at, Duration::ZERO).await;
            assert!(matches!(checked, Checked::Releasing), "the tick waited");
            tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
                .await
                .expect("the release runs");
            gate.open.notify_one();
        }
    };

    let now = crate::now();
    let watch = claim(now).await.expect("claimed");
    run_late_failure(watch, now).await;
    // The release's task records the failure: the try counts once and the claim ends.
    let mut recorded = read().await;
    for _ in 0..200 {
        if recorded.claim_token.is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        recorded = read().await;
    }
    assert_eq!(
        recorded.claim_token, None,
        "the failed release kept the watch"
    );
    assert_eq!(
        recorded.attempts, 1,
        "the failed release was not counted once"
    );
    assert_eq!(recorded.state, RollbackWatchState::Watching);
    assert!(recorded.next_attempt_at.is_some_and(|at| at > now));
    assert_eq!(w.live_id(app).await, Some(v2.id));
    assert!(
        claim(now).await.is_none(),
        "the watch backs off before its next try"
    );

    // Past one more window, the next release fails the same way, and the watcher stops.
    let late = recorded.watch_until + ROLLBACK_WATCH_WINDOW + time::Duration::seconds(1);
    let watch = claim(late).await.expect("due again");
    run_late_failure(watch, late).await;
    let mut recorded = read().await;
    for _ in 0..200 {
        if recorded.state != RollbackWatchState::Watching && recorded.issue_node_id.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        recorded = read().await;
    }
    assert_eq!(recorded.state, RollbackWatchState::RollbackBlocked);
    // The last try counts too, and the issue is the `gave_up` one (Kimi round 13, finding 3).
    let reason = recorded.reason.clone().unwrap_or_default();
    assert!(reason.contains("gave up after 2 tries"), "{reason}");
    assert_eq!(
        recorded
            .issue_plan
            .as_ref()
            .and_then(|p| p.get("kind"))
            .and_then(Value::as_str),
        Some("gave_up")
    );
    let issue_id = recorded
        .issue_node_id
        .expect("an issue asks a person to look");
    let issue = w.s.issues.get(&w.s, &w.o(), issue_id).await.unwrap();
    assert!(
        issue.content.title.contains("stopped watching"),
        "{}",
        issue.content.title
    );
    assert_eq!(w.live_id(app).await, Some(v2.id));
    assert!(
        claim(late + time::Duration::hours(1)).await.is_none(),
        "the watcher tried again"
    );
}

/// A live hook that never ends.
struct EndlessHook {
    entered: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl crate::apps::deployments::LiveReleaseHook for EndlessHook {
    async fn live_changed(
        &self,
        _tenant: TenantId,
        _app: NodeId,
        _before: Option<&Value>,
        _after: &Value,
        _actor: &Actor,
    ) -> Result<()> {
        self.entered.notify_one();
        std::future::pending().await
    }
}

/// Kimi round 13, finding 1: an automatic release that never ends (here a hook that never
/// answers) stops at its time limit ([`AUTO_RELEASE_TIMEOUT`]) and fails through its cleanup.
/// The claim goes back to the deciding tick, the release's task records the try (past one more
/// window: the watcher gives up with an issue), and the live switch is free again. Before the
/// fix the release renewed its hold for ever: no tick took the watch again, so neither
/// [`RELEASE_DEADLINE`] nor an issue ended it, and the live switch stayed taken.
#[tokio::test]
async fn a_release_that_never_ends_stops_at_its_time_limit() {
    let w = world().await;
    let app = w.app("endless").await;
    let v1 = w.proven_static(app, "v1", "<h1>v1</h1>").await;
    let now = crate::now();
    w.record(app, v1.id, now - time::Duration::minutes(5), 400, 0, 100, 0)
        .await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    w.record(app, v2.id, crate::now(), 60, 30, 25, 10).await;
    let store = w.s.apps.store();
    let hook = Arc::new(EndlessHook {
        entered: tokio::sync::Notify::new(),
    });
    w.s.apps.add_live_hook(hook.clone());
    w.s.apps
        .set_auto_release_timeout(Some(Duration::from_millis(300)));
    let cfg = AutoRollbackConfig::default();
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    // Past one more window (so the recorded failure gives up), before the release deadline.
    let late = watch.watch_until + ROLLBACK_WATCH_WINDOW + time::Duration::seconds(1);
    assert!(late < watch.watch_until + RELEASE_DEADLINE);
    let watch = store
        .claim_rollback_watches(
            late,
            late + WATCH_LEASE,
            MAX_WATCHES_PER_TENANT_PER_TICK,
            MAX_WATCHES_PER_TICK,
        )
        .await
        .unwrap()
        .into_iter()
        .find(|x| x.deployment_id == v2.id)
        .expect("due");
    let checked = check_one_within(&w.s, &watch, &cfg, late, Duration::ZERO).await;
    assert!(matches!(checked, Checked::Releasing), "the tick waited");
    tokio::time::timeout(Duration::from_secs(10), hook.entered.notified())
        .await
        .expect("the release runs");

    let read = || async {
        store
            .get_rollback_watch(w.team.id, v2.id)
            .await
            .unwrap()
            .unwrap()
    };
    let mut recorded = read().await;
    for _ in 0..200 {
        if recorded.state != RollbackWatchState::Watching && recorded.issue_node_id.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        recorded = read().await;
    }
    assert_eq!(
        recorded.state,
        RollbackWatchState::RollbackBlocked,
        "the release that never ends still holds the watch"
    );
    let reason = recorded.reason.clone().unwrap_or_default();
    assert!(reason.contains("gave up after 1 tries"), "{reason}");
    assert!(
        recorded.issue_node_id.is_some(),
        "an issue asks a person to look"
    );
    assert_eq!(w.live_id(app).await, Some(v2.id));
    // The live switch is free again.
    let switch = tokio::time::timeout(
        Duration::from_secs(5),
        w.s.apps.lock_live_switch(w.team.id, app),
    )
    .await
    .expect("the live switch is still taken");
    assert!(switch.is_ok());
}

/// A live hook that panics.
struct PanickingHook;

#[async_trait::async_trait]
impl crate::apps::deployments::LiveReleaseHook for PanickingHook {
    async fn live_changed(
        &self,
        _tenant: TenantId,
        _app: NodeId,
        _before: Option<&Value>,
        _after: &Value,
        _actor: &Actor,
    ) -> Result<()> {
        panic!("the hook panicked (on purpose, in a test)");
    }
}

/// Kimi round 10, findings 1 and 2: a release whose end cannot be recorded with the deciding
/// tick's token (here it panics after it took the claim, so the claim is never handed back) is
/// answered as a failure, and after its hold ran out and past [`RELEASE_DEADLINE`] the watcher
/// gives up with an issue instead of starting it again.
#[tokio::test]
async fn a_release_that_panics_is_not_started_for_ever() {
    let w = world().await;
    let app = w.app("panicking").await;
    let v1 = w.proven_static(app, "v1", "<h1>v1</h1>").await;
    let now = crate::now();
    w.record(app, v1.id, now - time::Duration::minutes(5), 400, 0, 100, 0)
        .await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    w.record(app, v2.id, crate::now(), 60, 30, 25, 10).await;
    let store = w.s.apps.store();
    w.s.apps.add_live_hook(Arc::new(PanickingHook));
    let cfg = AutoRollbackConfig::default();
    let claim = |at: OffsetDateTime| {
        let store = store.clone();
        async move {
            store
                .claim_rollback_watches(
                    at,
                    at + WATCH_LEASE,
                    MAX_WATCHES_PER_TENANT_PER_TICK,
                    MAX_WATCHES_PER_TICK,
                )
                .await
                .unwrap()
                .into_iter()
                .find(|x| x.deployment_id == v2.id)
        }
    };

    let now = crate::now();
    let watch = claim(now).await.expect("claimed");
    let checked = check_one_within(&w.s, &watch, &cfg, now, WATCH_TIMEOUT).await;
    assert!(
        matches!(checked, Checked::Failed { gave_up: false }),
        "the panic was not answered as a failure"
    );
    let recorded = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recorded.state, RollbackWatchState::Watching);
    assert_ne!(
        recorded.claim_token, watch.claim_token,
        "the release still holds it"
    );
    assert_eq!(w.live_id(app).await, Some(v2.id));

    // Before the deadline (the hold ran out), the release is tried again.
    let held_until = recorded.claimed_until.expect("held");
    let again = held_until + time::Duration::seconds(1);
    assert!(again < recorded.watch_until + RELEASE_DEADLINE);
    let watch = claim(again).await.expect("due again");
    let checked = check_one_within(&w.s, &watch, &cfg, again, WATCH_TIMEOUT).await;
    assert!(matches!(checked, Checked::Failed { gave_up: false }));

    // Past the deadline: given up, not started again.
    let recorded = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    let late = (recorded.watch_until + RELEASE_DEADLINE).max(recorded.claimed_until.unwrap())
        + time::Duration::seconds(1);
    let watch = claim(late).await.expect("due again");
    let checked = check_one_within(&w.s, &watch, &cfg, late, WATCH_TIMEOUT).await;
    let Checked::Outcome(WatchOutcome::RollbackBlocked { reason, .. }) = checked else {
        panic!("the watcher did not give up");
    };
    assert!(reason.contains("gave up"), "{reason}");
    let recorded = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recorded.state, RollbackWatchState::RollbackBlocked);
    assert!(recorded.issue_node_id.is_some());
    assert_eq!(w.live_id(app).await, Some(v2.id));
}

/// Kimi round 11, finding 1: earlier failed evaluations never stop a release that is due
/// before [`RELEASE_DEADLINE`]: a watch that failed to read its signals and then sees them over
/// the threshold after the end of its window still rolls back.
#[tokio::test]
async fn a_late_trigger_after_failed_evaluations_still_rolls_back() {
    let w = world().await;
    let app = w.app("recovered").await;
    let v1 = w.proven_static(app, "v1", "<h1>v1</h1>").await;
    let now = crate::now();
    w.record(app, v1.id, now - time::Duration::minutes(5), 400, 0, 100, 0)
        .await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    w.record(app, v2.id, crate::now(), 60, 30, 25, 10).await;
    let store = w.s.apps.store();
    let cfg = AutoRollbackConfig::default();
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    let failure = Error::Internal("the runtime could not be read (unavailable)".into());
    let now = crate::now();
    for _ in 0..2 {
        assert!(!after_failure(&w.s, &watch, &failure, now).await.unwrap());
    }
    // Due just after one more window past the end of the watch.
    let late = watch.watch_until + ROLLBACK_WATCH_WINDOW + time::Duration::minutes(1);
    let watch = store
        .claim_rollback_watches(
            late,
            late + WATCH_LEASE,
            MAX_WATCHES_PER_TENANT_PER_TICK,
            MAX_WATCHES_PER_TICK,
        )
        .await
        .unwrap()
        .into_iter()
        .find(|x| x.deployment_id == v2.id)
        .expect("due");
    assert_eq!(watch.attempts, 2);
    let checked = check_one_within(&w.s, &watch, &cfg, late, WATCH_TIMEOUT).await;
    assert!(
        matches!(checked, Checked::Outcome(WatchOutcome::RolledBack { .. })),
        "the release did not run"
    );
    assert_ne!(w.live_id(app).await, Some(v2.id));
}

/// Kimi round 8: a release that runs longer than one hold keeps the watch. The renewal moves
/// the end of the hold ahead while the release holds the token, so a tick after the first hold
/// ran out finds nothing to take; it stops when the release's token is gone or when it is
/// dropped.
#[tokio::test]
async fn a_long_release_keeps_its_hold_while_it_runs() {
    let w = world().await;
    let app = w.app("long-release").await;
    w.publish_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    let store = w.s.apps.store();
    let now = crate::now();
    let hold = Uuid::now_v7();
    // The release took the claim, and its first hold ends in a second.
    assert!(
        store
            .hand_over_rollback_watch(
                w.team.id,
                v2.id,
                store
                    .claim_rollback_watches(now, now + WATCH_LEASE, 10, 10)
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|w| w.deployment_id == v2.id)
                    .unwrap()
                    .claim_token,
                Some(hold),
                now + time::Duration::seconds(1)
            )
            .await
            .unwrap()
    );
    let held_until = || {
        let store = store.clone();
        let tenant = w.team.id;
        async move {
            store
                .get_rollback_watch(tenant, v2.id)
                .await
                .unwrap()
                .unwrap()
                .claimed_until
                .unwrap()
        }
    };
    let renewal = ClaimRenewal::start(
        store.clone(),
        w.team.id,
        v2.id,
        hold,
        Duration::from_millis(50),
        RELEASE_CLAIM_HOLD,
        AUTO_RELEASE_TIMEOUT,
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(held_until().await > now + time::Duration::minutes(29));
    // A tick long after the first hold ran out takes nothing.
    let later = now + RELEASE_CLAIM_HOLD - time::Duration::minutes(1);
    let taken = store
        .claim_rollback_watches(
            later,
            later + WATCH_LEASE,
            MAX_WATCHES_PER_TENANT_PER_TICK,
            MAX_WATCHES_PER_TICK,
        )
        .await
        .unwrap();
    assert!(!taken.iter().any(|x| x.deployment_id == v2.id));
    // Dropped (the release ended): the hold is no longer moved.
    drop(renewal);
    let end = now + time::Duration::seconds(5);
    assert!(
        store
            .hand_over_rollback_watch(w.team.id, v2.id, Some(hold), Some(hold), end)
            .await
            .unwrap()
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!((held_until().await - end).abs() < time::Duration::milliseconds(1));
    // The token gone (handed back): a renewal changes nothing and stops.
    let renewal = ClaimRenewal::start(
        store.clone(),
        w.team.id,
        v2.id,
        hold,
        Duration::from_millis(50),
        RELEASE_CLAIM_HOLD,
        AUTO_RELEASE_TIMEOUT,
    );
    assert!(
        store
            .hand_over_rollback_watch(w.team.id, v2.id, Some(hold), None, end)
            .await
            .unwrap()
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(watch.claim_token, None);
    assert!((watch.claimed_until.unwrap() - end).abs() < time::Duration::milliseconds(1));
    drop(renewal);
}

/// Kimi round 14, finding 2: the renewal of a release's hold stops after the release's time
/// limit, so a final write that never ends keeps the watch at most one more hold.
#[tokio::test]
async fn the_renewal_of_a_hold_stops_after_the_time_limit() {
    let w = world().await;
    let app = w.app("renewal-limit").await;
    w.publish_static(app, "v1", "<h1>v1</h1>").await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    let store = w.s.apps.store();
    let now = crate::now();
    let hold = Uuid::now_v7();
    assert!(
        store
            .hand_over_rollback_watch(
                w.team.id,
                v2.id,
                store
                    .claim_rollback_watches(now, now + WATCH_LEASE, 10, 10)
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|w| w.deployment_id == v2.id)
                    .unwrap()
                    .claim_token,
                Some(hold),
                now + time::Duration::seconds(1)
            )
            .await
            .unwrap()
    );
    let renewal = ClaimRenewal::start(
        store.clone(),
        w.team.id,
        v2.id,
        hold,
        Duration::from_millis(50),
        RELEASE_CLAIM_HOLD,
        Duration::from_millis(200),
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Past the limit: the hold set now is not moved again.
    let end = now + time::Duration::seconds(5);
    assert!(
        store
            .hand_over_rollback_watch(w.team.id, v2.id, Some(hold), Some(hold), end)
            .await
            .unwrap()
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    let watch = store
        .get_rollback_watch(w.team.id, v2.id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        (watch.claimed_until.unwrap() - end).abs() < time::Duration::milliseconds(1),
        "the renewal still runs past its limit"
    );
    drop(renewal);
}

/// Kimi round 14, finding 1: a release that stops at its time limit while the static start
/// waits for the runtime to stop its instance still stops that instance (the start runs as a
/// task of its own), so no live instance is left running.
#[tokio::test]
async fn a_release_cut_off_during_the_static_start_still_stops_its_instance() {
    let w = world().await;
    let app = w.app("static-start").await;
    let v1 = w.proven_static(app, "v1", "<h1>v1</h1>").await;
    let now = crate::now();
    w.record(app, v1.id, now - time::Duration::minutes(5), 400, 0, 100, 0)
        .await;
    let v2 = w.publish_static(app, "v2", "<h1>v2</h1>").await;
    w.record(app, v2.id, crate::now(), 60, 30, 25, 10).await;
    let store = w.s.apps.store();
    let gate = Arc::new(tokio::sync::Notify::new());
    *w.flaky.stop_gate.lock().unwrap() = Some(gate.clone());
    *w.flaky.last_started.lock().unwrap() = None;
    w.s.apps
        .set_auto_release_timeout(Some(Duration::from_millis(300)));
    let cfg = AutoRollbackConfig::default();
    let now = crate::now();
    let watch = store
        .claim_rollback_watches(
            now,
            now + WATCH_LEASE,
            MAX_WATCHES_PER_TENANT_PER_TICK,
            MAX_WATCHES_PER_TICK,
        )
        .await
        .unwrap()
        .into_iter()
        .find(|x| x.deployment_id == v2.id)
        .expect("due");
    let checked = check_one_within(&w.s, &watch, &cfg, now, WATCH_TIMEOUT).await;
    assert!(
        matches!(checked, Checked::Failed { gave_up: false }),
        "the release did not stop at its time limit"
    );
    assert_eq!(w.live_id(app).await, Some(v2.id));
    let started = w
        .flaky
        .last_started
        .lock()
        .unwrap()
        .expect("the static image started");
    // The runtime answers the stop late; the instance is stopped then.
    gate.notify_one();
    let mut state = None;
    for _ in 0..100 {
        state = Some(w.driver.status(w.team.id, started).await.unwrap().state);
        if state == Some(InstanceState::Stopped) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        state,
        Some(InstanceState::Stopped),
        "the started live instance was left running"
    );
}

/// Backlog T-551 (card PUBLISH-2): a trash of the app after `decide` read `seen` ends the
/// automatic rollback release, both when the app stays in the trash and when it is restored
/// before the release runs.
#[tokio::test]
async fn a_trash_between_decision_and_release_ends_an_automatic_rollback() {
    let w = world().await;
    let store = w.s.apps.store();
    let cfg = AutoRollbackConfig::default();

    for (name, restore) in [("trash-then-restore", true), ("trash-stays-trashed", false)] {
        let app = w.app(name).await;
        let v1 = w
            .proven_static(app, &format!("{name}-1"), "<h1>v1</h1>")
            .await;
        let now = crate::now();
        w.record(app, v1.id, now - time::Duration::minutes(5), 400, 0, 100, 0)
            .await;
        let v2 = w
            .publish_static(app, &format!("{name}-2"), "<h1>v2</h1>")
            .await;
        w.record(app, v2.id, crate::now(), 60, 30, 25, 10).await;

        let now = crate::now();
        let watch = store
            .claim_rollback_watches(
                now,
                now + WATCH_LEASE,
                MAX_WATCHES_PER_TENANT_PER_TICK,
                MAX_WATCHES_PER_TICK,
            )
            .await
            .unwrap()
            .into_iter()
            .find(|x| x.deployment_id == v2.id)
            .expect("due");
        let Decision::Release(release) = decide(&w.s, &watch, &cfg, now).await.unwrap() else {
            panic!("{name}: expected automatic rollback release decision");
        };
        assert_eq!(release.seen, 0, "{name}: no trash before decide");

        w.s.nodes.trash(&w.o(), app, None).await.unwrap();
        if restore {
            w.s.nodes
                .restore(&w.o(), app, crate::nodes::RestoreRequest::default())
                .await
                .unwrap();
        }
        assert!(
            w.s.typed_nodes.last_trash(w.team.id, app).await.unwrap() > release.seen,
            "{name}: trash must advance last_trash past decide's seen"
        );

        let outcome = release.run(&w.s, &watch, now).await.unwrap();
        assert!(
            matches!(outcome, WatchOutcome::RollbackBlocked { .. }),
            "{name}: expected RollbackBlocked after trash, got {outcome:?}"
        );
        assert_eq!(
            w.live_id(app).await,
            Some(v2.id),
            "{name}: live deployment must not roll back after trash"
        );
        assert!(
            w.rolled_back_entries(app).await.is_empty(),
            "{name}: no AppRolledBack entry may be written"
        );
    }
}

mod start_check;
mod suggestions;
