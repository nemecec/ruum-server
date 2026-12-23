//! Backlog T-468: two real `ruum-runtime-api` processes and one core over the Postgres stores of
//! the dev stack (`DATABASE_URL`) start each due job once, and none of an app that is suspended
//! or in the trash.
//!
//! Real here: the two processes (the binary, its settings, the credential file and its poll), the
//! core's internal listener over HTTP, the queue and its locks in Postgres, the sandbox directory
//! and the requests to the apps. The sandboxes are the memory driver's, and each app is a server
//! of this test. On staging `deploy/staging/ops/jobs-check.sh` proves it with a real sandbox.

mod support;

use axum::http::{HeaderMap, StatusCode, Uri};
use ruum_core::apps::jobs::store::PgJobStore;
use ruum_core::apps::jobs::{AppJobs, JobService};
use ruum_core::apps::runtime_tokens::verify_user;
use ruum_core::apps::sandboxes::{Locator, SandboxDirectory, SpecMaker, Upstream};
use ruum_core::apps::store::{
    Archive, DeploymentRow, DeploymentSource, DeploymentState, Environment as RecordEnv,
    NewDeployment,
};
use ruum_core::providers::{ProviderState, ProviderStatus};
use ruum_core::runtime::{
    Environment, ImageRef, InstanceState, InstanceStatus, Limits, MemoryDriver, MemoryRegistry,
    MemoryUsage, OciDigest, RuntimeDriver, SecretValue, ServiceSpec, WorkloadIdentity,
    WorkloadKind, WorkloadSpec,
};
use ruum_core::telemetry::query::LogQuery;
use ruum_core::telemetry::{ATTR_JOB, ATTR_OUTCOME, StoredValue};
use ruum_testkit::backend::Backend;
use ruum_testkit::gateway::RuntimeApiWorld;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::*;
use uuid::Uuid;

const TOKEN: &str = "jobs-live-credential-0123456789abcdefghij";
/// More than one space may run at a time (5), so the replicas come back for the rest.
const JOBS: usize = 7;
const SPACES: [&str; 3] = ["acme", "globex", "initech"];

/// One process of the runtime API; it ends with the test.
struct Replica {
    child: Child,
    log: PathBuf,
}

impl Drop for Replica {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Replica {
    fn start(w: &World, dir: &Path, name: &str) -> Self {
        let log = dir.join(format!("{name}.log"));
        let out = std::fs::File::create(&log).unwrap();
        let file = |name: &str| dir.join(name).to_str().unwrap().to_owned();
        let child = Command::new(env!("CARGO_BIN_EXE_ruum-runtime-api"))
            .env_clear()
            .env("RUST_LOG", "info")
            .env("RUUM_RUNTIME_BIND", "127.0.0.1:0")
            .env("RUUM_RUNTIME_ISSUER", ISSUER)
            .env(
                "RUUM_RUNTIME_INTERNAL_URL",
                format!("http://{}", w.internal),
            )
            .env("RUUM_RUNTIME_WORKLOAD_JWKS_FILE", file("workload.json"))
            .env("RUUM_RUNTIME_USER_JWKS_FILE", file("user.json"))
            .env("RUUM_RUNTIME_CALLER_NETWORK", "core")
            .env("RUUM_RUNTIME_JOBS_TOKEN_FILE", file("jobs-token"))
            .stdin(Stdio::null())
            .stderr(out.try_clone().unwrap())
            .stdout(out)
            .spawn()
            .unwrap();
        Self { child, log }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap()
    }

    /// The runs of the due time `due` that this process sent to an app.
    fn runs(&self, due: i64) -> Vec<String> {
        self.log()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .map(|l| l["fields"].clone())
            .filter(|f| f["message"] == "a job run starts" && f["due"].as_i64() == Some(due))
            .map(|f| f["run"].as_str().unwrap().to_owned())
            .collect()
    }
}

/// A request that an app got: the job's path, the run's ID and the `Ruum-User`.
#[derive(Clone, Debug)]
struct Hit {
    path: String,
    run: String,
    user: String,
}

type Hits = Arc<Mutex<Vec<Hit>>>;

/// An app that takes 300 ms for each request. Its port.
async fn app(hits: Hits) -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let answer = move |uri: Uri, h: HeaderMap| {
        let hits = hits.clone();
        async move {
            let get = |n: &str| {
                let v = h.get(n).map(|v| v.to_str().unwrap().to_owned());
                v.unwrap_or_default()
            };
            hits.lock().unwrap().push(Hit {
                path: uri.path().to_owned(),
                run: get("ruum-request-id"),
                user: get("ruum-user"),
            });
            tokio::time::sleep(Duration::from_millis(300)).await;
            StatusCode::OK
        }
    };
    tokio::spawn(async move { axum::serve(l, axum::Router::new().fallback(answer)).await });
    port
}

fn image() -> OciDigest {
    OciDigest::of(b"jobs-live node22 image")
}

fn identity(tenant: ruum_core::TenantId, app: ruum_core::NodeId, id: Uuid) -> WorkloadIdentity {
    WorkloadIdentity {
        tenant,
        app,
        deployment: id,
        environment: Environment::Live,
    }
}

fn spec_of(row: &DeploymentRow) -> WorkloadSpec {
    WorkloadSpec {
        identity: identity(row.tenant_id, row.app_node_id, row.id),
        kind: WorkloadKind::Service(ServiceSpec {
            port: 3000,
            health: None,
            idle_timeout: Some(Duration::from_secs(300)),
        }),
        image: ImageRef::Oci(image()),
        command: Vec::new(),
        env: Vec::new(),
        previous_secrets: Vec::new(),
        workload_token: SecretValue::new(format!("jobs-live-{}", Uuid::now_v7().simple())),
        limits: Limits {
            cpu_millis: 250,
            memory_bytes: 64 << 20,
            disk_bytes: 64 << 20,
        },
        routes: Vec::new(),
        egress_allow: None,
    }
}

/// Makes a live sandbox deployment with `jobs` that went live 4 minutes ago.
async fn deploy(w: &World, pool: &sqlx::PgPool, seed: &AppSeed, jobs: &Value) -> Uuid {
    let id = Uuid::now_v7();
    let d = NewDeployment {
        image_digest: None,
        id,
        app_node_id: seed.app,
        environment: RecordEnv::Live,
        state: DeploymentState::Live,
        short_id: ruum_core::apps::slugs::short_id(),
        label: None,
        draft: None,
        new_chunks: Vec::new(),
        source: DeploymentSource {
            kind: "folder".into(),
            node_id: None,
            version_id: None,
            files: Some(Vec::new()),
        },
        archive: Archive {
            content_hash: [7u8; 32],
            size: 1,
            chunks: Vec::new(),
        },
        manifest: Some(json!({ "runtime": "node22", "start": "node s.js", "jobs": jobs })),
        stages: json!([]),
        migrations: json!([]),
        published_from: None,
        expires_at: None,
    };
    let ctx = World::ctx(seed.tenant, seed.owner);
    let store = w.state.services.apps.store();
    store.insert_deployment(&ctx, d).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    let done = sqlx::query(
        "update app_deployments set published_at = now() - interval '4 minutes' \
         where tenant_id = $1 and id = $2",
    )
    .bind(seed.tenant.0)
    .bind(id)
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(done.rows_affected(), 1);
    tx.commit().await.unwrap();
    id
}

async fn suspend(w: &World, seed: &AppSeed) {
    let typed = &w.state.services.typed_nodes;
    let row = typed.get(seed.tenant, seed.app).await.unwrap().unwrap();
    let status = ProviderStatus {
        node_id: seed.app,
        state: ProviderState::Suspended,
        generation: row.generation + 1,
        observed_version_id: None,
        reason: Some("over_quota".into()),
        message: None,
        detail: None,
        export: None,
        at: ruum_core::now(),
    };
    typed.report(seed.tenant, &status).await.unwrap();
}

/// The records of jobs in the app's logs: how many of each outcome.
async fn outcomes(w: &World, seed: &AppSeed) -> BTreeMap<String, usize> {
    let ctx = World::ctx(seed.tenant, seed.owner);
    let services = &w.state.services;
    let query = LogQuery::default();
    let logs = services
        .telemetry
        .search_logs(services, &ctx, seed.app, query)
        .await
        .unwrap();
    let mut n = BTreeMap::new();
    for l in logs
        .items
        .iter()
        .filter(|l| l.fields.contains_key(ATTR_JOB))
    {
        let Some(StoredValue::Text(outcome)) = l.fields.get(ATTR_OUTCOME) else {
            panic!("{l:?}")
        };
        *n.entry(outcome.clone()).or_insert(0) += 1;
    }
    n
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_processes_start_each_due_job_once() {
    let backend = Backend::postgres().await;
    let (state, db) = backend.world().await;
    let db = db.expect("a database of its own");
    let pool = db.pool().clone();

    let registry = MemoryRegistry::new();
    let usage = Arc::new(MemoryUsage::new());
    let driver = Arc::new(MemoryDriver::new(registry.clone(), usage));
    let ports: Arc<Mutex<HashMap<ruum_core::NodeId, u16>>> = Arc::default();
    let (d, p, jobs_pool) = (driver.clone(), ports.clone(), pool.clone());
    let tweak: Tweak = Arc::new(move |s: &mut ruum_core::Services| {
        let store = Arc::new(PgJobStore::new(jobs_pool.clone()));
        s.set_app_jobs(AppJobs::new(store, SecretValue::new(TOKEN)).unwrap());
        let p = p.clone();
        let locator: Locator = Arc::new(move |st: &InstanceStatus| {
            let port = p.lock().unwrap().get(&st.identity.app).copied()?;
            (st.state == InstanceState::Running).then(|| Upstream {
                host: "127.0.0.1".into(),
                port,
            })
        });
        let spec: SpecMaker = Arc::new(|row: DeploymentRow| {
            let spec = Some(spec_of(&row));
            Box::pin(async move { spec })
        });
        let driver: Arc<dyn RuntimeDriver> = d.clone();
        s.sandboxes = Some(Arc::new(
            SandboxDirectory::new(s.apps.store().clone(), driver, locator).with_spec_maker(spec),
        ));
    });
    let w = World::over(state, Opts::default(), Some(tweak))
        .await
        .unwrap();

    // Once an hour, 2 minutes ago: due once now, and not again while the test runs.
    let at = ruum_core::now() - time::Duration::minutes(2);
    let schedule = format!("{} * * * *", at.minute());
    let due = at.unix_timestamp() - at.unix_timestamp().rem_euclid(60);
    let jobs: Value = (0..JOBS)
        .map(|i| {
            let path = format!("/jobs/{i}");
            let job = json!({ "schedule": schedule, "path": path, "timeout_seconds": 20 });
            (format!("j{i}"), job)
        })
        .collect::<serde_json::Map<_, _>>()
        .into();
    let mut apps = Vec::new();
    let names = SPACES.map(|s| (s, "garden"));
    let stopped = [("acme", "suspended"), ("acme", "trashed")];
    for (space, slug) in names.into_iter().chain(stopped) {
        let a = w.seed_app(space, slug, &[]).await.unwrap();
        let mut seed = w.seed(&a).unwrap();
        seed.live = deploy(&w, &pool, &seed, &jobs).await;
        registry.push(&identity(seed.tenant, seed.app, seed.live), &image());
        let hits = Hits::default();
        let port = app(hits.clone()).await;
        ports.lock().unwrap().insert(seed.app, port);
        apps.push((slug, seed, hits));
    }
    suspend(&w, &apps[3].1).await;
    let trashed = &apps[4].1;
    let ctx = World::ctx(trashed.tenant, trashed.owner);
    let nodes = &w.state.services.nodes;
    nodes.trash(&ctx, trashed.app, None).await.unwrap();

    let dir = std::env::temp_dir().join(format!("ruum-jobs-live-{}", Uuid::now_v7().simple()));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("workload.json"), w.issuer.jwks().to_string()).unwrap();
    std::fs::write(dir.join("user.json"), w.users.jwks().to_string()).unwrap();
    std::fs::write(dir.join("jobs-token"), format!("{TOKEN}\n")).unwrap();
    let writer = tokio::spawn(JobService::new(&w.state.services).publish_forever());
    let replicas = ["one", "two"].map(|n| Replica::start(&w, &dir, n));

    let count = || {
        apps.iter()
            .map(|a| a.2.lock().unwrap().len())
            .sum::<usize>()
    };
    let want = SPACES.len() * JOBS;
    let end = Instant::now() + Duration::from_secs(90);
    while count() < want && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // Two more rounds of both processes: a second start of a due time would come now.
    tokio::time::sleep(Duration::from_secs(11)).await;
    let logs = || replicas.each_ref().map(Replica::log).join("\n---\n");
    assert_eq!(count(), want, "{}", logs());

    let mut runs = HashSet::new();
    for (slug, seed, hits) in &apps {
        let hits = hits.lock().unwrap().clone();
        let mut paths: Vec<String> = hits.iter().map(|h| h.path.clone()).collect();
        paths.sort();
        let instances = driver
            .instances_of(&identity(seed.tenant, seed.app, seed.live))
            .await
            .unwrap();
        let ended = outcomes(&w, seed).await;
        if *slug != "garden" {
            assert_eq!(paths, Vec::<String>::new(), "{slug} got a job");
            assert!(instances.is_empty(), "{slug} got a sandbox");
            let skipped = usize::from(*slug == "suspended") * JOBS;
            assert_eq!(ended.get("skipped").copied().unwrap_or(0), skipped);
            assert_eq!(ended.values().sum::<usize>(), skipped, "{slug}: {ended:?}");
            continue;
        }
        let each: Vec<String> = (0..JOBS).map(|i| format!("/jobs/{i}")).collect();
        assert_eq!(paths, each, "each job once");
        assert_eq!(ended, BTreeMap::from([("succeeded".to_owned(), JOBS)]));
        for h in hits {
            let t = verify_user(&h.user, &w.rt.user_keys.get(), ISSUER).unwrap();
            let me = format!("app:{}", seed.app.0);
            assert_eq!((t.sub, t.aud, t.actor), (me.clone(), me, "app".to_owned()));
            assert!(runs.insert(h.run), "a run came twice");
        }
    }

    // Both processes took part in the rounds, and each run was sent by one of them.
    let sent = replicas.each_ref().map(|r| r.runs(due));
    println!(
        "runs of the two processes: {} and {}",
        sent[0].len(),
        sent[1].len()
    );
    let mut all: Vec<String> = sent.concat();
    all.sort();
    let mut runs: Vec<String> = runs.into_iter().collect();
    runs.sort();
    assert_eq!(all, runs);
    for r in &replicas {
        let log = r.log();
        assert!(log.contains("the job scheduler runs"), "{log}");
        assert!(!log.contains("no due jobs from the core"), "{log}");
        assert!(!log.contains(TOKEN), "the credential is in a log");
    }

    drop(replicas);
    writer.abort();
    drop(w);
    let _ = std::fs::remove_dir_all(&dir);
    db.finish().await;
    backend.finish().await;
}
