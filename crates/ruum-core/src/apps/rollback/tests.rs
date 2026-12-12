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
    let (mut s, handles) = Services::in_memory_with_handles();
    let registry = MemoryRegistry::new();
    let runtime_usage = Arc::new(MemoryUsage::new());
    let driver = Arc::new(MemoryDriver::new(registry.clone(), runtime_usage.clone()));
    let mut parts = AppParts::memory(Some(handles.journal.clone()));
    parts.runtime = driver.clone();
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
                    manifest: Some(json!({ "runtime": "node22" })),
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
                }],
            )
            .await
            .unwrap()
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
        requests,
        gateway_5xx: 0,
        upstream_5xx: failing,
        sources: visitors,
        error_sources: error_visitors,
        anonymous: false,
        anonymous_error: false,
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

#[test]
fn only_exits_the_app_caused_are_crashes() {
    // Review finding 2: the platform's stops never count.
    assert!(is_app_crash(ExitStatus::completed(1)));
    assert!(is_app_crash(ExitStatus::completed(0)));
    assert!(is_app_crash(ExitStatus::of(ExitReason::OutOfMemory)));
    assert!(!is_app_crash(ExitStatus::of(ExitReason::Killed)));
    assert!(!is_app_crash(ExitStatus::of(ExitReason::TimedOut)));
}

#[test]
fn one_workspace_never_takes_a_whole_tick() {
    let watch = |tenant: TenantId| RollbackWatch {
        tenant_id: tenant,
        app_node_id: NodeId::new(),
        deployment_id: Uuid::now_v7(),
        previous_deployment_id: Uuid::now_v7(),
        published_at: crate::now(),
        watch_until: crate::now() + ROLLBACK_WATCH_WINDOW,
        migrations_applied: 0,
        state: RollbackWatchState::Watching,
        crash_count: 0,
        unhealthy_count: 0,
        last_crashed_instance: None,
        resolved_at: None,
        reason: None,
        issue_node_id: None,
        rolled_back_to_id: None,
        attempts: 0,
        next_attempt_at: None,
    };
    let (busy, quiet) = (TenantId::new(), TenantId::new());
    let mut all: Vec<RollbackWatch> = (0..500).map(|_| watch(busy)).collect();
    all.push(watch(quiet));
    let picked = fair_share(all);
    assert_eq!(
        picked.iter().filter(|w| w.tenant_id == busy).count(),
        MAX_WATCHES_PER_TENANT_PER_TICK
    );
    assert_eq!(picked.iter().filter(|w| w.tenant_id == quiet).count(), 1);
    let many: Vec<RollbackWatch> = (0..1_000).map(|_| watch(TenantId::new())).collect();
    assert_eq!(fair_share(many).len(), MAX_WATCHES_PER_TICK as usize);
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
    let v1 = w.publish_static(app, "v1", "<h1>v1</h1>").await;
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
async fn sandbox_crash_loop_rolls_back_and_opens_issue() {
    let w = world().await;
    let app = w.app("crashing-node").await;
    let v1 = w.release_node22_live(app, None, "v1", 0, json!([])).await;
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
    assert_eq!(round.rolled_back, 1);

    // Rolled back to v1 with `failed_check` and actor "the app".
    let new_live = w.live_id(app).await.unwrap();
    assert_ne!(new_live, v2.id);
    let replaced =
        w.s.apps
            .store()
            .get_deployment(w.team.id, app, v2.id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(replaced.state, DeploymentState::RolledBack);

    let entries = w.rolled_back_entries(app).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].data["reason"], "failed_check");
    assert_eq!(entries[0].actor.actor.kind, PrincipalKind::App);
    assert_eq!(entries[0].actor.actor.id, PrincipalId(app.0));

    let watch =
        w.s.apps
            .store()
            .get_rollback_watch(w.team.id, v2.id)
            .await
            .unwrap()
            .unwrap();
    let issue_id = watch.issue_node_id.expect("crash issue opened");
    let issue = w.s.issues.get(&w.s, &w.o(), issue_id).await.unwrap();
    assert!(issue.content.title.contains("crashed"));
    assert_eq!(issue.node.created_by.actor.kind, PrincipalKind::App);
}

#[tokio::test]
async fn sandbox_failed_health_checks_roll_back_while_healthy_or_stopped_do_not() {
    let w = world().await;
    let app = w.app("unhealthy-node").await;
    let v1 = w.release_node22_live(app, None, "v1", 0, json!([])).await;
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
    assert_eq!(round.rolled_back, 1);
    let entries = w.rolled_back_entries(app).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].data["reason"], "failed_check");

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
    let v1 = w.release_node22_live(app, None, "v1", 0, json!([])).await;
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
                }],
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
/// `Exited(TimedOut)`) is not a crash of the app and never rolls back; the app's own exit does.
#[tokio::test]
async fn platform_stops_never_count_as_crashes() {
    let w = world().await;
    let app = w.app("stopped-by-platform").await;
    let v1 = w.release_node22_live(app, None, "v1", 0, json!([])).await;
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
            .list_active_rollback_watches(at, 100)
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
    let v1 = w.publish_static(app, "v1", "<h1>v1</h1>").await;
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
                }),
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
