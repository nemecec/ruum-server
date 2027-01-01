//! The usage service over the in-memory services, with the memory and the Postgres usage store:
//! who pays for the runtime's use, `AppUsage`, the storage snapshot, and the order of the caps.

use super::caps::{CapLevel, MeterCaps, UsageCaps};
use super::memory::MemoryUsageStore;
use super::postgres::PgUsageStore;
use super::runtime::{EgressBatch, EgressHour, EgressProxies, EgressUsage};
use super::service::OVER_LIMIT;
use super::store::{Counter, Payer, Suspension, UsageStore};
use super::store_tests::Faulty;
use super::*;
use crate::Services;
use crate::actor::{Context, PrincipalRef};
use crate::apps::store::{
    Archive, DeploymentRow, DeploymentSource, DeploymentState, Environment, GatewayMetricSlot,
    NewDeployment,
};
use crate::error::ErrorCode;
use crate::identity::VerifiedLogin;
use crate::ids::{PrincipalId, UserId};
use crate::nodes::OnConflict;
use crate::providers::ProviderState;
use crate::runtime::{
    self, ImageRef, InstanceId, InstanceState, Limits, MemoryDriver, MemoryRegistry, OciDigest,
    RuntimeDriver, RuntimeUsage, RuntimeUsageSink, SecretValue, ServiceSpec, WorkloadIdentity,
    WorkloadKind, WorkloadSpec,
};
use crate::tenants::Plan;
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;

struct World {
    s: Services,
    parts: UsageParts,
    registry: Arc<MemoryRegistry>,
    driver: Arc<MemoryDriver>,
}

#[derive(Clone, Copy)]
struct Space {
    tenant: TenantId,
    owner: UserId,
    root: NodeId,
}

impl Space {
    fn ctx(&self) -> Context {
        Context {
            tenant: self.tenant,
            actor: Actor::user(self.owner),
            scope: None,
            idempotency_key: None,
        }
    }
}

fn world(store: Arc<dyn UsageStore>) -> World {
    let (mut s, handles) = Services::in_memory_with_handles();
    let mut parts = crate::apps::AppParts::memory(Some(handles.journal.clone()));
    let metering = UsageParts::new(store);
    let registry = MemoryRegistry::new();
    let driver = Arc::new(MemoryDriver::new(registry.clone(), metering.meter.clone()));
    parts.usage = metering.sink.clone();
    parts.metering = metering.clone();
    parts.runtime = driver.clone();
    crate::apps::install(&mut s, parts).unwrap();
    World {
        s,
        parts: metering,
        registry,
        driver,
    }
}

fn identity(d: &DeploymentRow) -> WorkloadIdentity {
    WorkloadIdentity {
        tenant: d.tenant_id,
        app: d.app_node_id,
        deployment: d.id,
        environment: match d.environment {
            Environment::Live => runtime::Environment::Live,
            Environment::Preview => runtime::Environment::Preview,
        },
    }
}

impl World {
    async fn space(&self, name: &str) -> Space {
        let run = Uuid::now_v7().simple().to_string();
        let login = VerifiedLogin {
            issuer: "https://issuer.i8.test".into(),
            subject: format!("{name}-{run}"),
            email: Some(format!("{name}-{run}@example.test")),
            email_verified: true,
            name: None,
            id_token: None,
        };
        let owner = self.s.identity.upsert_from_login(&login).await.unwrap().id;
        let actor = Actor::user(owner);
        let t = self
            .s
            .tenants
            .create_team(&actor, name.into())
            .await
            .unwrap();
        let store = self.s.apps.store();
        store
            .ensure_tenant_settings(t.id, &[name.to_string()])
            .await
            .unwrap();
        Space {
            tenant: t.id,
            owner,
            root: t.root_node_id,
        }
    }

    async fn app(&self, space: &Space, name: &str) -> NodeId {
        let new = crate::apps::CreateApp {
            reuse_retired_address: false,
            parent_id: space.root,
            name: name.into(),
            settings: None,
            on_conflict: OnConflict::Fail,
        };
        let made = self.s.apps.create(&space.ctx(), new).await.unwrap();
        made.value.node.id
    }

    async fn deploy(
        &self,
        ctx: &Context,
        app: NodeId,
        environment: Environment,
        runtime: &str,
    ) -> DeploymentRow {
        let id = Uuid::now_v7();
        let archive = Archive {
            content_hash: *blake3::hash(id.as_bytes()).as_bytes(),
            size: 1000,
            chunks: Vec::new(),
        };
        let new = NewDeployment {
            image_digest: None,
            id,
            app_node_id: app,
            environment,
            state: match environment {
                Environment::Live => DeploymentState::Live,
                Environment::Preview => DeploymentState::Ready,
            },
            short_id: crate::apps::slugs::short_id(),
            label: None,
            draft: None,
            new_chunks: Vec::new(),
            source: DeploymentSource {
                kind: "folder".into(),
                node_id: None,
                version_id: None,
                files: Some(Vec::new()),
            },
            archive,
            manifest: Some(serde_json::json!({ "runtime": runtime, "start": "x" })),
            stages: serde_json::json!([]),
            migrations: serde_json::json!([]),
            published_from: None,
            expires_at: None,
        };
        let store = self.s.apps.store();
        store.insert_deployment(ctx, new).await.unwrap()
    }

    async fn start(&self, d: &DeploymentRow) -> InstanceId {
        let digest = OciDigest::of(b"i8 test image");
        self.registry.push(&identity(d), &digest);
        let spec = WorkloadSpec {
            identity: identity(d),
            kind: WorkloadKind::Service(ServiceSpec {
                port: 3000,
                health: None,
                idle_timeout: None,
            }),
            image: ImageRef::Oci(digest),
            command: Vec::new(),
            env: Vec::new(),
            previous_secrets: Vec::new(),
            workload_token: SecretValue::new("i8-token"),
            limits: Limits {
                cpu_millis: 250,
                memory_bytes: 64 << 20,
                disk_bytes: 64 << 20,
            },
            routes: Vec::new(),
            egress_allow: None,
        };
        self.driver.start(spec).await.unwrap().id
    }

    async fn stopped(&self, t: TenantId, i: InstanceId) -> bool {
        self.driver.status(t, i).await.unwrap().state == InstanceState::Stopped
    }

    async fn use_bytes(&self, tenant: TenantId, app: NodeId, quantity: i64, at: OffsetDateTime) {
        let e = UsageEvent {
            tenant,
            app,
            deployment: None,
            charged: Charged::App,
            meter: Meter::TelemetryBytes,
            quantity,
            at,
        };
        self.s.apps.usage().record(e).await.unwrap();
    }

    /// The state and the reason that `getApp` answers.
    async fn status(&self, space: &Space, app: NodeId) -> (ProviderState, Option<String>) {
        let a = self.s.apps.get(&space.ctx(), app).await.unwrap();
        (a.status.state, a.status.reason)
    }

    /// Another server replica: its own memory, the same stores.
    fn replica(&self) -> UsageService {
        self.replica_on(self.parts.store.clone())
    }

    fn replica_on(&self, store: Arc<dyn UsageStore>) -> UsageService {
        UsageService::new(UsageParts::new(store), self.s.apps.clone())
    }
}

/// Previews stop at 100 telemetry bytes, the live apps at 200.
fn caps(_: Plan) -> UsageCaps {
    let at = |n| MeterCaps {
        telemetry_bytes: Some(n),
        ..MeterCaps::OFF
    };
    UsageCaps {
        previews: at(100),
        space: at(200),
    }
}

/// An egress proxy with one batch, which it gives until the batch is confirmed.
struct FakeEgress(std::sync::Mutex<Option<EgressBatch>>);

#[async_trait]
impl EgressUsage for FakeEgress {
    async fn next(&self, stored: Option<Uuid>) -> Result<EgressBatch> {
        let mut b = self.0.lock().unwrap();
        if b.as_ref().is_some_and(|b| Some(b.id) == stored) {
            *b = None;
        }
        Ok(b.clone().unwrap_or(EgressBatch {
            id: Uuid::now_v7(),
            made_at: crate::now(),
            hours: Vec::new(),
        }))
    }
}

/// An egress proxy that ends in a rollout.
struct DeadEgress;

#[async_trait]
impl EgressUsage for DeadEgress {
    async fn next(&self, _: Option<Uuid>) -> Result<EgressBatch> {
        Err(crate::Error::Internal("no answer".into()))
    }
}

struct Proxies(Vec<Arc<dyn EgressUsage>>);

#[async_trait]
impl EgressProxies for Proxies {
    async fn proxies(&self) -> Result<Vec<Arc<dyn EgressUsage>>> {
        Ok(self.0.clone())
    }
}

fn one(proxy: &Arc<FakeEgress>) -> Arc<Proxies> {
    Arc::new(Proxies(vec![proxy.clone()]))
}

/// Only proxies that stop.
struct Ending(Arc<FakeEgress>);

#[async_trait]
impl EgressProxies for Ending {
    async fn proxies(&self) -> Result<Vec<Arc<dyn EgressUsage>>> {
        Ok(Vec::new())
    }

    async fn stopping(&self) -> Result<Vec<Arc<dyn EgressUsage>>> {
        Ok(vec![self.0.clone()])
    }
}

/// The counters of a proxy that stops do not wait for the next pass.
#[tokio::test]
async fn a_proxy_that_stops_is_counted_at_once() {
    let w = world(Arc::new(MemoryUsageStore::default()));
    let proxy = Arc::new(FakeEgress(std::sync::Mutex::new(Some(EgressBatch {
        id: Uuid::now_v7(),
        made_at: crate::now(),
        hours: vec![EgressHour {
            identity: WorkloadIdentity {
                tenant: TenantId::new(),
                app: NodeId::new(),
                deployment: Uuid::now_v7(),
                environment: crate::runtime::Environment::Live,
            },
            hour: crate::now(),
            bytes: 1,
        }],
    }))));
    let ends = Arc::new(Ending(proxy.clone()));
    let usage = Arc::new(w.replica().with_egress(ends));
    let run = tokio::spawn(usage.run_stopping_egress(Duration::from_millis(10)));
    for _ in 0..500 {
        if proxy.0.lock().unwrap().is_none() {
            run.abort();
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("nobody took the last batch");
}

/// A live workload is charged to the app, a preview and a build to the deployer: an agent with
/// its user.
async fn workloads_are_charged(store: Arc<dyn UsageStore>) {
    let w = world(store);
    let space = w.space("charged").await;
    let app = w.app(&space, "garden").await;
    let live = w
        .deploy(&space.ctx(), app, Environment::Live, "node22")
        .await;
    let agent = PrincipalId(Uuid::now_v7());
    let mut by_agent = space.ctx();
    by_agent.actor = Actor {
        actor: PrincipalRef {
            kind: PrincipalKind::Agent,
            id: agent,
        },
        on_behalf_of: Some(space.owner),
    };
    let preview = w
        .deploy(&by_agent, app, Environment::Preview, "node22")
        .await;
    let run = |d: &DeploymentRow, secs| RuntimeUsage::Instance {
        identity: identity(d),
        instance: InstanceId::new(),
        run_started: crate::now() - Duration::from_secs(secs),
        ran: Duration::from_secs(secs),
        memory_bytes: 64 << 20,
    };
    let meter = &w.parts.meter;
    meter.record(run(&live, 10));
    meter.record(run(&live, 5));
    meter.record(run(&preview, 7));
    meter.record(RuntimeUsage::Build {
        identity: identity(&preview),
        took: Duration::from_millis(29_500),
    });
    // A deployment that does not exist, or that belongs to another space, charges nobody.
    let mut foreign = identity(&preview);
    foreign.tenant = w.space("other").await.tenant;
    meter.record(RuntimeUsage::Build {
        identity: foreign,
        took: Duration::from_secs(1),
    });
    let now = crate::now();
    let hour = hour_of(now);
    let egress = [(&live, 100), (&preview, 40)].map(|(d, bytes)| EgressHour {
        identity: identity(d),
        hour,
        bytes,
    });
    let batch = EgressBatch {
        id: Uuid::now_v7(),
        made_at: now,
        hours: egress.into(),
    };
    let proxy = Arc::new(FakeEgress(std::sync::Mutex::new(Some(batch.clone()))));
    // A replica stores the batch, but the answer of the store is lost: nothing is confirmed.
    let lossy = UsageParts::new(Faulty::new(w.parts.store.clone(), 1));
    let crashed = UsageService::new(lossy, w.s.apps.clone()).with_egress(one(&proxy));
    crashed.flush().await;
    assert_eq!(*proxy.0.lock().unwrap(), Some(batch), "not confirmed");
    // Another replica gets the same batch, and it counts once.
    let service = UsageService::new(w.parts.clone(), w.s.apps.clone()).with_egress(one(&proxy));
    service.flush().await;
    service.flush().await;
    assert_eq!(*proxy.0.lock().unwrap(), None);

    let rows = |t| {
        let store = w.parts.store.clone();
        async move {
            let to = now + time::Duration::hours(1);
            let rows = store
                .counters(t, now - time::Duration::hours(2), to)
                .await
                .unwrap();
            let mut sums: BTreeMap<(Meter, Payer), i64> = BTreeMap::new();
            for (Counter { meter, payer, .. }, q) in rows {
                *sums.entry((meter, payer)).or_default() += q;
            }
            sums
        }
    };
    let deployer = Payer::Agent {
        id: agent.0,
        on_behalf_of: Some(space.owner.0),
    };
    let want: BTreeMap<(Meter, Payer), i64> = [
        ((Meter::InstanceSeconds, Payer::App), 15),
        ((Meter::MemoryMbSeconds, Payer::App), 15 * 64),
        ((Meter::EgressBytes, Payer::App), 100),
        ((Meter::PreviewInstanceSeconds, deployer), 7),
        ((Meter::BuildSeconds, deployer), 30),
        ((Meter::EgressBytes, deployer), 40),
    ]
    .into();
    assert_eq!(rows(space.tenant).await, want);
    assert!(rows(foreign.tenant).await.is_empty());

    let u = service.app_usage(space.tenant).await.unwrap();
    // The runs may have ended in the first seconds of a month.
    if month_of(now) < now - time::Duration::hours(1) {
        let want = AppUsage {
            apps: 1,
            instance_seconds: 22,
            egress_bytes: 140,
            build_seconds: 30,
            ..AppUsage::default()
        };
        assert_eq!(u, want);
    }
    let other = service.app_usage(foreign.tenant).await.unwrap();
    assert_eq!(other, AppUsage::default());
}

/// A build of a live deployment is the platform's rebuild of a lost image (card APP-HEAL): the
/// app pays, also for a release that an automatic rollback made as the app (Kimi's review of
/// run 41, finding 2). A live build of a preview, or of another space's release, charges nobody.
async fn a_rebuild_is_charged_to_the_app(store: Arc<dyn UsageStore>) {
    let w = world(store);
    let (space, other) = (w.space("healed").await, w.space("other").await);
    let app = w.app(&space, "garden").await;
    let mut as_app = space.ctx();
    as_app.actor = Actor {
        actor: PrincipalRef {
            kind: PrincipalKind::App,
            id: PrincipalId(app.0),
        },
        on_behalf_of: None,
    };
    let by_person = w
        .deploy(&space.ctx(), app, Environment::Live, "node22")
        .await;
    let by_rollback = w.deploy(&as_app, app, Environment::Live, "node22").await;
    let preview = w
        .deploy(&space.ctx(), app, Environment::Preview, "node22")
        .await;
    let mut wrong = identity(&preview);
    wrong.environment = runtime::Environment::Live;
    let mut foreign = identity(&by_rollback);
    foreign.tenant = other.tenant;
    for (identity, secs) in [
        (identity(&by_person), 20),
        (identity(&by_rollback), 30),
        (wrong, 400),
        (foreign, 5000),
    ] {
        let took = Duration::from_secs(secs);
        w.parts.meter.record(RuntimeUsage::Build { identity, took });
    }
    let service = UsageService::new(w.parts.clone(), w.s.apps.clone());
    service.flush().await;
    let to = crate::now() + time::Duration::hours(1);
    let from = to - time::Duration::hours(3);
    let rows = |t| w.parts.store.counters(t, from, to);
    let mut paid = BTreeMap::new();
    for (Counter { meter, payer, .. }, q) in rows(space.tenant).await.unwrap() {
        *paid.entry((meter, payer)).or_insert(0) += q;
    }
    assert_eq!(paid, [((Meter::BuildSeconds, Payer::App), 50)].into());
    assert!(rows(other.tenant).await.unwrap().is_empty());
}

/// The egress proxy's word charges nobody by itself (I8-02): only a deployment of the tenant, the
/// app and the environment that it names counts, whatever the age of its ID. An hour that has
/// not begun counts as the current one.
async fn egress_is_charged_by_the_records(store: Arc<dyn UsageStore>) {
    let w = world(store);
    let (space, other) = (w.space("egress").await, w.space("other").await);
    let ctx = space.ctx();
    let app = w.app(&space, "garden").await;
    let second = w.app(&space, "second").await;
    let old = w.deploy(&ctx, app, Environment::Live, "node22").await;
    let live = w.deploy(&ctx, app, Environment::Live, "node22").await;
    let preview = w.deploy(&ctx, app, Environment::Preview, "node22").await;
    let now = crate::now();
    let id = |tenant, app, deployment, environment| WorkloadIdentity {
        tenant,
        app,
        deployment,
        environment,
    };
    let (on_live, on_preview) = (runtime::Environment::Live, runtime::Environment::Preview);
    let unknown = Uuid::now_v7();
    let hour = |identity, bytes| EgressHour {
        identity,
        hour: hour_of(now),
        bytes,
    };
    let ahead = EgressHour {
        hour: hour_of(now) + time::Duration::hours(1),
        ..hour(identity(&live), 4)
    };
    let batch = EgressBatch {
        id: Uuid::now_v7(),
        made_at: now,
        hours: vec![
            hour(identity(&live), 1),
            hour(identity(&old), 2),
            ahead,
            // Unknown, of another tenant, app or environment.
            hour(id(space.tenant, app, unknown, on_live), 1000),
            hour(id(space.tenant, app, unknown, on_preview), 1000),
            hour(id(other.tenant, app, live.id, on_live), 1000),
            hour(id(TenantId::new(), app, live.id, on_live), 1000),
            hour(id(space.tenant, second, old.id, on_live), 1000),
            hour(id(space.tenant, app, preview.id, on_live), 1000),
            hour(id(space.tenant, app, live.id, on_preview), 1000),
        ],
    };
    let proxy = Arc::new(FakeEgress(std::sync::Mutex::new(Some(batch))));
    let service = w.replica().with_egress(one(&proxy));
    service.flush().await;
    assert_eq!(*proxy.0.lock().unwrap(), None, "the batch is confirmed");
    let store = &w.parts.store;
    let (from, to) = (now - time::Duration::days(1), now + time::Duration::days(1));
    let rows = store.counters(space.tenant, from, to).await.unwrap();
    let want = Counter {
        // The flush may run in the hour after `now`.
        hour: rows.first().unwrap().0.hour,
        app,
        meter: Meter::EgressBytes,
        payer: Payer::App,
    };
    let sum: i64 = rows.iter().map(|r| r.1).sum();
    assert_eq!(sum, 7);
    assert!(rows.iter().all(|(c, _)| Counter {
        hour: want.hour,
        ..*c
    } == want));
    assert!(rows.iter().all(|(c, _)| c.hour <= hour_of(crate::now())));
    let all = store.all_totals(from, to).await.unwrap();
    assert_eq!(all.keys().collect::<Vec<_>>(), [&space.tenant]);
}

/// Each proxy of a rollout has its own batch, confirmed there only, and one that does not answer
/// holds up no other (cards I-8 and EGRESS-1).
async fn every_egress_proxy_is_counted(store: Arc<dyn UsageStore>) {
    let w = world(store);
    let space = w.space("rollout").await;
    let app = w.app(&space, "garden").await;
    let live = w
        .deploy(&space.ctx(), app, Environment::Live, "node22")
        .await;
    let now = crate::now();
    let with = |bytes| {
        Arc::new(FakeEgress(std::sync::Mutex::new(Some(EgressBatch {
            id: Uuid::now_v7(),
            made_at: now,
            hours: vec![EgressHour {
                identity: identity(&live),
                hour: hour_of(now),
                bytes,
            }],
        }))))
    };
    let (old, new) = (with(3), with(40));
    let proxies = Proxies(vec![Arc::new(DeadEgress), old.clone(), new.clone()]);
    let service = w.replica().with_egress(Arc::new(proxies));
    service.flush().await;
    service.flush().await;
    assert_eq!(*old.0.lock().unwrap(), None, "confirmed");
    assert_eq!(*new.0.lock().unwrap(), None, "confirmed");
    let (from, to) = (now - time::Duration::days(1), now + time::Duration::days(1));
    let rows = w.parts.store.counters(space.tenant, from, to).await;
    assert_eq!(rows.unwrap().iter().map(|r| r.1).sum::<i64>(), 43);
}

/// The month ends with the current hour (I8-04): a row of a later hour is not in the answer, and
/// not in the check of the caps, also over the end of a month.
async fn a_later_hour_is_not_in_the_month(store: Arc<dyn UsageStore>) {
    use time::macros::datetime;
    let w = world(store);
    let space = w.space("clock").await;
    let app = w.app(&space, "garden").await;
    let new_year = datetime!(2027-01-01 00:00 UTC);
    w.use_bytes(space.tenant, app, 5, datetime!(2026-12-31 23:10 UTC))
        .await;
    w.use_bytes(space.tenant, app, 500, new_year).await;
    w.parts.sink.flush().await;
    let service = w.replica().with_caps(caps);
    for (now, bytes) in [
        (datetime!(2026-12-31 22:59:59 UTC), 0),
        (datetime!(2026-12-31 23:00 UTC), 5),
        (datetime!(2026-12-31 23:59:59 UTC), 5),
        (new_year, 500),
    ] {
        let u = service.app_usage_at(space.tenant, now).await.unwrap();
        assert_eq!(u.telemetry_bytes, bytes, "{now}");
        service.enforce(now).await.unwrap();
        assert_eq!(service.levels().is_empty(), bytes < 100, "{now}");
    }
}

/// One replica measures the day; archives count once each, ended previews not.
async fn storage_is_a_daily_snapshot(store: Arc<dyn UsageStore>) {
    let w = world(store);
    let (space, empty) = (w.space("stored").await, w.space("empty").await);
    let app = w.app(&space, "garden").await;
    let ctx = space.ctx();
    w.deploy(&ctx, app, Environment::Live, "static").await;
    let p = w.deploy(&ctx, app, Environment::Preview, "static").await;
    let (one, two) = (w.replica(), w.replica());
    let now = crate::now();
    one.pass(now).await;
    let u = one.app_usage(space.tenant).await.unwrap();
    assert_eq!((u.apps, u.storage_bytes), (1, 2000));
    assert_eq!(
        w.parts.store.storage_bytes(empty.tenant).await.unwrap(),
        None
    );
    // The preview ends: the same day keeps its number, the next day measures again.
    let apps = w.s.apps.store();
    apps.set_deployment_state(space.tenant, p.id, DeploymentState::Expired)
        .await
        .unwrap();
    two.pass(now).await;
    let u = two.app_usage(space.tenant).await.unwrap();
    assert_eq!(u.storage_bytes, 2000);
    two.pass(now + time::Duration::days(1)).await;
    let u = one.app_usage(space.tenant).await.unwrap();
    assert_eq!(u.storage_bytes, 1000);
}

/// A process that claims the snapshot of a day and dies does not stop the others: they measure
/// when its claim has run out.
async fn a_dead_claim_is_taken_over(store: Arc<dyn UsageStore>) {
    use super::store::{SNAPSHOT_LEASE, StorageClaim};
    let w = world(store);
    let space = w.space("claimed").await;
    let app = w.app(&space, "garden").await;
    w.deploy(&space.ctx(), app, Environment::Live, "static")
        .await;
    // Both passes are on one day.
    let now = crate::now().replace_time(time::Time::from_hms(12, 0, 0).unwrap());
    let store = &w.parts.store;
    let dead = store.claim_storage_day(space.tenant, now.date(), now).await;
    assert!(matches!(dead.unwrap(), StorageClaim::Mine(_)));
    let other = w.replica();
    other.pass(now).await;
    assert_eq!(store.storage_bytes(space.tenant).await.unwrap(), None);
    other.pass(now + SNAPSHOT_LEASE).await;
    let bytes = store.storage_bytes(space.tenant).await.unwrap();
    assert_eq!(bytes, Some(1000));
}

/// The previews stop first, then the live apps are suspended; the next month they serve again.
/// Another space notices nothing.
async fn caps_stop_previews_first(store: Arc<dyn UsageStore>) {
    let w = world(store);
    let (space, other) = (w.space("capped").await, w.space("free").await);
    let ctx = space.ctx();
    let app = w.app(&space, "garden").await;
    let live = w.deploy(&ctx, app, Environment::Live, "node22").await;
    let preview = w.deploy(&ctx, app, Environment::Preview, "node22").await;
    let site = w.app(&space, "site").await;
    w.deploy(&ctx, site, Environment::Live, "static").await;
    let draft = w.app(&space, "draft").await;
    let theirs = w.app(&other, "garden").await;
    let their_live = w
        .deploy(&other.ctx(), theirs, Environment::Live, "node22")
        .await;
    let (li, pi, ti) = (
        w.start(&live).await,
        w.start(&preview).await,
        w.start(&their_live).await,
    );
    let service = w.replica().with_caps(caps);
    let (tenant, now) = (space.tenant, crate::now());
    let draft_before = w.status(&space, draft).await;
    let refused = |env| match service.check_cap(tenant, env) {
        Ok(()) => false,
        Err(e) => {
            assert_eq!(e.to_api().code, ErrorCode::PlanLimitReached);
            true
        }
    };

    w.use_bytes(tenant, app, 99, now).await;
    w.parts.sink.flush().await;
    service.enforce(now).await.unwrap();
    assert!(service.levels().is_empty());
    assert!(!refused(Environment::Preview));

    w.use_bytes(tenant, site, 1, now).await;
    w.parts.sink.flush().await;
    service.enforce(now).await.unwrap();
    assert_eq!(
        service.levels(),
        [(tenant, CapLevel::PreviewsStopped)].into()
    );
    assert!(refused(Environment::Preview) && !refused(Environment::Live));
    assert!(w.stopped(tenant, pi).await, "the preview stops first");
    assert!(!w.stopped(tenant, li).await, "the live app goes on");
    assert_eq!(w.status(&space, app).await.0, ProviderState::Ready);

    w.use_bytes(tenant, app, 100, now).await;
    w.parts.sink.flush().await;
    service.enforce(now).await.unwrap();
    assert!(refused(Environment::Preview) && refused(Environment::Live));
    assert!(w.stopped(tenant, li).await);
    let suspended = (ProviderState::Suspended, Some(OVER_LIMIT.to_string()));
    assert_eq!(w.status(&space, app).await, suspended);
    assert_eq!(w.status(&space, site).await, suspended);
    assert_eq!(w.status(&space, draft).await, draft_before);
    assert_eq!(w.parts.store.suspensions().await.unwrap().len(), 2);
    assert!(!service.stops(other.tenant, Environment::Preview));
    assert!(!w.stopped(other.tenant, ti).await);
    assert_eq!(w.status(&other, theirs).await.0, ProviderState::Ready);

    // A replica that starts while the sums cannot be read takes the stored suspensions, and
    // starts nothing again.
    let faulty = Faulty::new(w.parts.store.clone(), 0);
    let no_sums = |on| {
        faulty
            .no_sums
            .store(on, std::sync::atomic::Ordering::SeqCst)
    };
    let again = w.replica_on(faulty.clone()).with_caps(caps);
    no_sums(true);
    again.first_check().await.unwrap();
    assert!(again.stops(tenant, Environment::Live));
    assert!(!again.stops(other.tenant, Environment::Live));
    assert_eq!(w.status(&space, app).await, suspended);
    assert_eq!(w.parts.store.suspensions().await.unwrap().len(), 2);
    // The same when its first read of the suspensions fails too. When they cannot be read at
    // all, it does not start.
    for (faults, starts) in [(1, true), (2, false)] {
        let once = w.replica_on(faulty.clone()).with_caps(caps);
        faulty
            .no_marks
            .store(faults, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(once.first_check().await.is_ok(), starts);
        assert_eq!(once.stops(tenant, Environment::Live), starts);
    }
    assert_eq!(w.status(&space, app).await, suspended);
    // Then it finds the same and changes nothing.
    no_sums(false);
    again.enforce(now).await.unwrap();
    assert_eq!(again.levels(), service.levels());
    assert_eq!(w.status(&space, app).await, suspended);

    // The next month: both replicas let the apps serve.
    let next = month_of(now) + time::Duration::days(32);
    let (a, b) = tokio::join!(service.enforce(next), again.enforce(next));
    a.unwrap();
    b.unwrap();
    assert!(!refused(Environment::Preview) && !refused(Environment::Live));
    assert_eq!(w.status(&space, app).await.0, ProviderState::Ready);
    assert_eq!(w.status(&space, site).await.0, ProviderState::Ready);
    assert!(w.parts.store.suspensions().await.unwrap().is_empty());
}

macro_rules! both {
    ($($case:ident),* $(,)?) => {
        mod in_memory {
            use super::*;
            $(#[tokio::test]
            async fn $case() {
                super::$case(Arc::new(MemoryUsageStore::new())).await;
            })*
        }
        mod in_postgres {
            use super::*;
            $(#[sqlx::test(migrations = "../../migrations")]
            async fn $case(pool: PgPool) {
                super::$case(Arc::new(PgUsageStore::new(pool))).await;
            })*
        }
    };
}
/// Opposite changes of two replicas (one still sees the old month) never leave an app
/// suspended without its suspension, so a later check always finds it.
async fn opposite_changes_leave_no_app_behind(store: Arc<dyn UsageStore>) {
    let w = world(store);
    let space = w.space("race").await;
    let app = w.app(&space, "garden").await;
    w.deploy(&space.ctx(), app, Environment::Live, "static")
        .await;
    let s = Suspension {
        tenant: space.tenant,
        app,
    };
    let (a, b) = (w.replica(), w.replica());
    for _ in 0..25 {
        let (x, y, z) = tokio::join!(a.mark_suspended(s), b.resume(s), b.mark_suspended(s));
        x.unwrap();
        y.unwrap();
        z.unwrap();
        let (state, _) = w.status(&space, app).await;
        let marked = w.parts.store.suspensions().await.unwrap().contains(&s);
        assert!(state != ProviderState::Suspended || marked, "left behind");
        let _ = tokio::join!(a.resume(s), b.mark_suspended(s));
        let (state, _) = w.status(&space, app).await;
        let marked = w.parts.store.suspensions().await.unwrap().contains(&s);
        assert!(state != ProviderState::Suspended || marked, "left behind");
    }
    a.enforce(crate::now()).await.unwrap();
    assert_eq!(w.status(&space, app).await.0, ProviderState::Ready);
}

/// A run counts while it goes on, so a cap stops an app that never scales to zero. Its end adds
/// only the rest, also when an answer of the store was lost.
async fn a_run_counts_before_it_ends(store: Arc<dyn UsageStore>) {
    let w = world(store);
    let space = w.space("long").await;
    let app = w.app(&space, "garden").await;
    let live = w
        .deploy(&space.ctx(), app, Environment::Live, "node22")
        .await;
    let i = w.start(&live).await;
    let lossy = UsageParts {
        store: Faulty::new(w.parts.store.clone(), 1),
        ..w.parts.clone()
    };
    let service = UsageService::new(lossy, w.s.apps.clone()).with_caps(|_| UsageCaps {
        space: MeterCaps {
            instance_seconds: Some(2),
            ..MeterCaps::OFF
        },
        ..UsageCaps::OFF
    });
    let used = async || {
        let now = crate::now();
        let store = &w.parts.store;
        let (from, to) = (
            now - time::Duration::days(1),
            now + time::Duration::hours(1),
        );
        let t = store.totals(space.tenant, from, to).await.unwrap();
        t.get(Meter::InstanceSeconds)
    };
    // The sweep of the driver looks at the running instance.
    assert!(!w.stopped(space.tenant, i).await);
    service.flush().await;
    service.flush().await;
    assert_eq!(used().await, 1, "it runs, and counts once");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(!w.stopped(space.tenant, i).await);
    service.pass(crate::now()).await;
    assert!(w.stopped(space.tenant, i).await, "the cap stops it");
    let before = used().await;
    assert!(before >= 2);
    service.flush().await;
    assert!(used().await <= before + 1, "the end adds only the rest");
}

/// The gateways' reports count for the live deployments of the app that they name, also for a
/// replaced one; a preview, or an app of another space, charges nobody. A report that comes
/// again, also to another replica, adds nothing.
async fn requests_of_live_deployments_count(store: Arc<dyn UsageStore>) {
    let w = world(store);
    let (space, other) = (w.space("busy").await, w.space("other").await);
    let ctx = space.ctx();
    let app = w.app(&space, "garden").await;
    let old = w.deploy(&ctx, app, Environment::Live, "static").await;
    let live = w.deploy(&ctx, app, Environment::Live, "static").await;
    let preview = w.deploy(&ctx, app, Environment::Preview, "static").await;
    let now = crate::now();
    let gateway = Uuid::now_v7();
    let slot = |tenant, deployment, requests| GatewayMetricSlot {
        tenant_id: tenant,
        app_node_id: app,
        deployment_id: deployment,
        gateway_id: gateway,
        slot_at: now,
        requests,
        upstream_5xx: 0,
        gateway_5xx: 0,
        sources: 0,
        error_sources: 0,
        anonymous: false,
        anonymous_error: false,
        people: 0,
        error_people: 0,
    };
    let requests = |service: &UsageService, tenant| {
        let store = service.store().clone();
        async move {
            let (from, to) = (month_of(now), now + time::Duration::hours(2));
            let t = store.totals(tenant, from, to).await.unwrap();
            t.get(Meter::Requests)
        }
    };
    // The first replica loses the store's answer and tries again.
    let lossy = UsageParts::new(Faulty::new(w.parts.store.clone(), 1));
    let (one, two) = (UsageService::new(lossy, w.s.apps.clone()), w.replica());
    one.observe_requests(&[slot(space.tenant, live.id, 5)], now);
    one.observe_requests(&[slot(space.tenant, live.id, 9)], now);
    one.observe_requests(&[slot(space.tenant, live.id, 7)], now);
    one.flush().await;
    one.flush().await;
    assert_eq!(requests(&one, space.tenant).await, 9);
    let more = [
        slot(space.tenant, live.id, 11),
        slot(space.tenant, old.id, 100),
        slot(space.tenant, preview.id, 1000),
        slot(space.tenant, Uuid::now_v7(), 1000),
        slot(other.tenant, live.id, 1000),
    ];
    two.observe_requests(&more, now);
    one.observe_requests(&more, now);
    tokio::join!(one.flush(), two.flush());
    assert_eq!(requests(&two, space.tenant).await, 111);
    assert_eq!(requests(&two, other.tenant).await, 0);
}

both!(
    a_run_counts_before_it_ends,
    opposite_changes_leave_no_app_behind,
    requests_of_live_deployments_count,
    workloads_are_charged,
    a_rebuild_is_charged_to_the_app,
    egress_is_charged_by_the_records,
    every_egress_proxy_is_counted,
    a_later_hour_is_not_in_the_month,
    storage_is_a_daily_snapshot,
    a_dead_claim_is_taken_over,
    caps_stop_previews_first,
);

/// No plan has a cap: no use stops anything.
#[tokio::test]
async fn the_caps_are_off() {
    let w = world(Arc::new(MemoryUsageStore::new()));
    let space = w.space("open").await;
    let app = w.app(&space, "garden").await;
    let live = w
        .deploy(&space.ctx(), app, Environment::Live, "node22")
        .await;
    let i = w.start(&live).await;
    let now = crate::now();
    w.use_bytes(space.tenant, app, i64::MAX, now).await;
    let service = w.replica();
    w.parts.sink.flush().await;
    service.pass(now).await;
    assert!(service.levels().is_empty());
    assert!(!w.stopped(space.tenant, i).await);
    for p in [Plan::Free, Plan::Personal, Plan::Team] {
        assert_eq!(UsageCaps::of(p), UsageCaps::OFF);
    }
}

/// The space's cap stops the previews too, whatever the previews' own cap says.
#[test]
fn the_levels_are_in_order() {
    let mut used = super::store::Totals::default();
    used.add(Meter::InstanceSeconds, 60);
    used.add(Meter::PreviewInstanceSeconds, 40);
    let at = |n| MeterCaps {
        instance_seconds: Some(n),
        ..MeterCaps::OFF
    };
    let level = |previews, space| UsageCaps { previews, space }.level(&used);
    assert_eq!(level(MeterCaps::OFF, MeterCaps::OFF), CapLevel::Open);
    assert_eq!(level(at(101), at(200)), CapLevel::Open);
    assert_eq!(level(at(100), at(101)), CapLevel::PreviewsStopped);
    assert_eq!(level(MeterCaps::OFF, at(100)), CapLevel::Suspended);
    assert!(CapLevel::Suspended.stops(Environment::Preview));
    assert!(!CapLevel::PreviewsStopped.stops(Environment::Live));
}

/// An app that went into the trash while it was suspended stays there when the cap ends.
#[tokio::test]
async fn a_resume_never_wakes_a_trashed_app() {
    let w = world(Arc::new(MemoryUsageStore::new()));
    let space = w.space("trash").await;
    let app = w.app(&space, "garden").await;
    w.deploy(&space.ctx(), app, Environment::Live, "static")
        .await;
    let service = w.replica().with_caps(caps);
    let now = crate::now();
    w.use_bytes(space.tenant, app, 500, now).await;
    w.parts.sink.flush().await;
    service.enforce(now).await.unwrap();
    let typed = &w.s.typed_nodes;
    let row = typed.get(space.tenant, app).await.unwrap().unwrap();
    assert_eq!(row.reason.as_deref(), Some(OVER_LIMIT));
    let trashed = crate::providers::ProviderStatus {
        node_id: app,
        state: ProviderState::Suspended,
        generation: row.generation + 10,
        observed_version_id: row.observed_version,
        reason: Some("trashed".into()),
        message: None,
        detail: None,
        export: None,
        at: now,
    };
    typed.report(space.tenant, &trashed).await.unwrap();
    service.enforce(now).await.unwrap();
    let off = w.replica();
    off.enforce(now).await.unwrap();
    let row = typed.get(space.tenant, app).await.unwrap().unwrap();
    assert_eq!(row.state, ProviderState::Suspended);
    assert_eq!(row.reason.as_deref(), Some("trashed"));
    assert!(w.parts.store.suspensions().await.unwrap().is_empty());
}
