//! Card R-5: the job scheduler against the in-memory core. A due job is one `POST` to its path in
//! the live sandbox with a `Ruum-User` of the app itself; one run at a time, one run per due
//! time over all replicas, the timeout, no runs of previews, replaced deployments, trashed or
//! suspended apps, and one record in the app's logs for each due time.

use super::cold::{cold_world, held_port, image, scaled_to_zero};
use super::support::*;
use async_trait::async_trait;
use ruum_core::apps::jobs::store::{JobKey, JobStore, Marked, MemoryJobStore, SyncJob};
use ruum_core::apps::jobs::wire::{
    ADDRESS, AddressAnswer, CLAIM, DONE, DoneAnswer, JobRun, NotStarted, RunDone, RunEnd, RunRef,
    START, StartAnswer,
};
use ruum_core::apps::jobs::{AppJobs, JobService, TENANT_RUNS};
use ruum_core::apps::runtime_tokens::verify_user;
use ruum_core::apps::store::{
    Archive, DeploymentSource, DeploymentState, Environment as RecordEnv, NewDeployment,
};
use ruum_core::process::{Stop, stop_pair};
use ruum_core::runtime::{Environment, SecretValue, WorkloadIdentity};
use ruum_core::telemetry::query::LogQuery;
use ruum_core::telemetry::{
    ATTR_DUE, ATTR_JOB, ATTR_OUTCOME, ATTR_REASON, ATTR_RUN, ATTR_STATUS, LogOrigin, StoredValue,
};
use ruum_runtime_api::Cut;
use ruum_runtime_api::core_api::{CoreError, CoreResult};
use ruum_runtime_api::limits::Caps;
use ruum_runtime_api::scheduler::{HttpJobCore, JobCore, Scheduler, Settings};
use ruum_testkit::gateway::{Env, RuntimeApiWorld};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use time::OffsetDateTime;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

pub(super) const TOKEN: &str = "t6-scheduler-credential-0123456789abcdef";
const FIVE: time::Duration = time::Duration::minutes(5);

pub(super) fn turn_on(s: &mut ruum_core::Services) {
    let store = Arc::new(MemoryJobStore::default());
    let mut jobs = AppJobs::new(store, SecretValue::new(TOKEN)).unwrap();
    // The wait has tests of its own in `apps/jobs/tests.rs`.
    jobs.longest_wait = Duration::ZERO;
    s.set_app_jobs(jobs);
}

async fn world() -> World {
    let tweak: Tweak = Arc::new(turn_on);
    World::with_services(Opts::default(), Some(tweak))
        .await
        .unwrap()
}

/// Changes the core's answer to the nth question for an address (from 0).
type Addresses = Box<dyn Fn(usize, AddressAnswer) -> AddressAnswer + Send + Sync>;

/// The core's service with a clock that the test sets.
struct Clocked {
    svc: JobService,
    now: Mutex<OffsetDateTime>,
    addresses: Mutex<Option<Addresses>>,
    asked: AtomicUsize,
}

fn core<T>(r: ruum_core::Result<T>) -> CoreResult<T> {
    r.map_err(|e| CoreError(e.to_string()))
}

#[async_trait]
impl JobCore for Clocked {
    async fn claim(&self, limit: u32) -> CoreResult<Vec<JobRun>> {
        let now = *self.now.lock().unwrap();
        core(self.svc.claim_at(limit, now).await)
    }
    async fn start(&self, r: &RunRef) -> CoreResult<StartAnswer> {
        core(self.svc.start(r).await)
    }
    async fn address(&self, r: &RunRef) -> CoreResult<AddressAnswer> {
        let n = self.asked.fetch_add(1, Ordering::SeqCst);
        let answer = core(self.svc.address(r).await)?;
        Ok(match &*self.addresses.lock().unwrap() {
            Some(change) => change(n, answer),
            None => answer,
        })
    }
    async fn alive(&self, r: &RunRef) -> CoreResult<bool> {
        core(self.svc.alive(r).await)
    }
    async fn done(&self, d: &RunDone) -> CoreResult<DoneAnswer> {
        core(self.svc.done(d).await)
    }
}

fn settings() -> Settings {
    Settings {
        poll: Duration::from_millis(50),
        wake_limit: Duration::from_secs(10),
        connect_limit: Duration::from_secs(5),
        ..Settings::default()
    }
}

struct Scene {
    core: Arc<Clocked>,
    scheduler: Arc<Scheduler>,
}

impl Scene {
    fn new(w: &World) -> Self {
        Self::with(w, settings())
    }

    fn with(w: &World, settings: Settings) -> Self {
        Self::until(w, settings, Stop::never())
    }

    fn until(w: &World, settings: Settings, stop: Stop) -> Self {
        let core = Arc::new(Clocked {
            svc: JobService::new(&w.state.services),
            now: Mutex::new(ruum_core::now()),
            addresses: Mutex::new(None),
            asked: AtomicUsize::new(0),
        });
        let scheduler = Scheduler::with_stop(w.rt.clone(), core.clone(), settings, stop);
        Self { core, scheduler }
    }

    /// One round at `now`, and the end of its runs. How many runs it claimed.
    async fn round_at(&self, now: OffsetDateTime) -> usize {
        let tasks = self.begin_at(now).await;
        let n = tasks.len();
        for t in tasks {
            t.await.unwrap();
        }
        n
    }

    async fn begin_at(&self, now: OffsetDateTime) -> Vec<tokio::task::JoinHandle<()>> {
        *self.core.now.lock().unwrap() = now;
        self.scheduler.round().await.unwrap()
    }
}

/// The next due time of `*/5 * * * *` (the deployments of a test go live now).
fn next_slot() -> OffsetDateTime {
    let now = ruum_core::now().unix_timestamp();
    OffsetDateTime::from_unix_timestamp(now - now.rem_euclid(300) + 300).unwrap()
}

fn every_five(path: &str, timeout: u64) -> Value {
    json!({ "schedule": "*/5 * * * *", "path": path, "timeout_seconds": timeout })
}

/// Makes a sandbox deployment with `jobs`; a live one replaces the app's live deployment.
async fn deploy(w: &World, seed: &AppSeed, jobs: Value, env: RecordEnv) -> Uuid {
    let id = Uuid::now_v7();
    let d = NewDeployment {
        image_digest: None,
        id,
        app_node_id: seed.app,
        environment: env,
        state: match env {
            RecordEnv::Live => DeploymentState::Live,
            RecordEnv::Preview => DeploymentState::Ready,
        },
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
    id
}

/// An app that records the heads of its requests and answers `status` after `delay`.
#[derive(Clone)]
struct App {
    url: String,
    heads: Arc<Mutex<Vec<String>>>,
    /// Requests whose connection was closed before the answer.
    cut: Arc<AtomicUsize>,
}

impl App {
    async fn listen(status: u16, delay: Duration) -> Self {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        Self::serve(l, status, delay)
    }

    fn serve(l: tokio::net::TcpListener, status: u16, delay: Duration) -> Self {
        let app = App {
            url: format!("http://{}", l.local_addr().unwrap()),
            heads: Arc::default(),
            cut: Arc::default(),
        };
        let me = app.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let me = me.clone();
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    while !head.ends_with(b"\r\n\r\n") {
                        match s.read_u8().await {
                            Ok(b) => head.push(b),
                            Err(_) => return,
                        }
                    }
                    let head = String::from_utf8(head).unwrap();
                    me.heads.lock().unwrap().push(head);
                    let mut rest = [0u8; 1];
                    tokio::select! {
                        () = tokio::time::sleep(delay) => {}
                        _ = s.read(&mut rest) => {
                            me.cut.fetch_add(1, Ordering::SeqCst);
                            return;
                        }
                    }
                    let answer = format!(
                        "HTTP/1.1 {status} X\r\nLocation: /elsewhere\r\nContent-Length: 2\r\n\
                         Connection: close\r\n\r\nok"
                    );
                    let _ = s.write_all(answer.as_bytes()).await;
                });
            }
        });
        app
    }

    fn hits(&self) -> usize {
        self.heads.lock().unwrap().len()
    }

    async fn until_hits(&self, n: usize) {
        for _ in 0..200 {
            if self.hits() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the app got {} of {n} requests", self.hits());
    }
}

/// A seeded app with `jobs` whose sandbox is `app`.
async fn app_with_jobs(w: &World, tenant: &str, slug: &str, app: &App, jobs: Value) -> AppSeed {
    let a = w.seed_app(tenant, slug, &[]).await.unwrap();
    w.set_upstream(&a, &app.url).await.unwrap();
    let mut seed = w.seed(&a).unwrap();
    seed.live = deploy(w, &seed, jobs, RecordEnv::Live).await;
    seed
}

fn text(v: Option<&StoredValue>) -> Option<String> {
    v.map(|v| match v {
        StoredValue::Text(s) => s.clone(),
        StoredValue::Int(n) => n.to_string(),
        other => panic!("{other:?}"),
    })
}

/// The records of jobs in the app's logs, as its owner reads them, sorted by due time:
/// `job outcome [reason|status]`.
async fn records(w: &World, seed: &AppSeed) -> Vec<String> {
    // The server's own task does this.
    let svc = JobService::new(&w.state.services);
    while svc.publish().await.unwrap() > 0 {}
    let ctx = World::ctx(seed.tenant, seed.owner);
    let logs = w
        .state
        .services
        .telemetry
        .search_logs(&w.state.services, &ctx, seed.app, LogQuery::default())
        .await
        .unwrap();
    let mut all: Vec<(Option<String>, String)> = logs
        .items
        .iter()
        .filter(|l| l.origin == LogOrigin::Platform && l.fields.contains_key(ATTR_JOB))
        .map(|l| {
            let f = |k: &str| text(l.fields.get(k));
            let mut s = format!("{} {}", f(ATTR_JOB).unwrap(), f(ATTR_OUTCOME).unwrap());
            if let Some(more) = f(ATTR_REASON).or(f(ATTR_STATUS)) {
                s = format!("{s} {more}");
            }
            let ran = !s.contains("skipped") && !s.contains("missed");
            assert_eq!(f(ATTR_RUN).is_some(), ran, "{s}");
            (f(ATTR_DUE), s)
        })
        .collect();
    all.sort();
    all.into_iter().map(|(_, s)| s).collect()
}

/// Done when: the path is called through the platform with an app-actor user token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_due_job_is_one_post_with_a_token_of_the_app_itself() {
    let w = world().await;
    let app = App::listen(200, Duration::ZERO).await;
    let jobs = json!({ "nightly": every_five("/jobs/nightly", 30) });
    let seed = app_with_jobs(&w, "acme", "garden", &app, jobs).await;
    let s = Scene::new(&w);
    let slot = next_slot();

    // Not due yet: the last due time was before the deployment went live.
    assert_eq!(s.round_at(slot - time::Duration::seconds(1)).await, 0);
    assert_eq!(s.round_at(slot).await, 1);
    // The same due time does not come back.
    assert_eq!(s.round_at(slot + time::Duration::minutes(4)).await, 0);
    assert_eq!(app.hits(), 1);

    let head = app.heads.lock().unwrap()[0].clone();
    assert!(
        head.starts_with("POST /jobs/nightly HTTP/1.1\r\n"),
        "{head}"
    );
    let headers: Vec<(String, String)> = head
        .lines()
        .skip(1)
        .filter_map(|l| l.split_once(": "))
        .map(|(n, v)| (n.to_ascii_lowercase(), v.to_owned()))
        .collect();
    let mut names: Vec<&str> = headers.iter().map(|(n, _)| n.as_str()).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "accept",
            "content-length",
            "host",
            "ruum-request-id",
            "ruum-user",
            "traceparent"
        ]
    );
    assert!(!head.contains(TOKEN));
    let user = &headers.iter().find(|(n, _)| n == "ruum-user").unwrap().1;
    let t = verify_user(user, &w.rt.user_keys.get(), ISSUER).unwrap();
    let me = format!("app:{}", seed.app.0);
    assert_eq!((t.aud, t.sub, t.actor), (me.clone(), me, "app".to_owned()));
    assert_eq!((t.env.as_str(), t.tenant.as_str()), ("live", "acme"));
    assert_eq!((t.on_behalf_of, t.chain), (None, vec![]));

    assert_eq!(records(&w, &seed).await, ["nightly succeeded 200"]);
    // The next one runs again.
    assert_eq!(s.round_at(slot + FIVE).await, 1);
    assert_eq!(app.hits(), 2);
}

/// Done when: with two runtime API replicas a due run starts exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_replicas_start_a_due_run_once() {
    let w = world().await;
    let app = App::listen(204, Duration::from_millis(30)).await;
    let jobs = json!({ "a": every_five("/a", 30), "b": every_five("/b", 30) });
    let seed = app_with_jobs(&w, "acme", "garden", &app, jobs).await;
    let (one, two) = (Scene::new(&w), Scene::new(&w));
    let slot = next_slot();
    for i in 0..5 {
        let now = slot + FIVE * i;
        let (a, b, c) = tokio::join!(one.round_at(now), two.round_at(now), two.round_at(now));
        assert_eq!(a + b + c, 2, "round {i}");
    }
    assert_eq!(app.hits(), 10);
    assert_eq!(records(&w, &seed).await.len(), 10);
}

/// Done when: one run at a time per job; due times while it goes on are skipped. Another job of
/// the app is not held up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_that_goes_on_skips_the_next_due_time() {
    let w = world().await;
    let app = App::listen(200, Duration::from_millis(1500)).await;
    // `other` is due once, together with the second due time of `slow` here.
    let slot = next_slot() + FIVE;
    let both = slot + FIVE;
    let once = format!("{} {} * * *", both.minute(), both.hour());
    let jobs = json!({
        "slow": every_five("/slow", 30),
        "other": { "schedule": once, "path": "/other" },
    });
    let seed = app_with_jobs(&w, "acme", "garden", &app, jobs).await;
    let (one, two) = (Scene::new(&w), Scene::new(&w));
    let first = one.begin_at(slot).await;
    assert_eq!(first.len(), 1);
    app.until_hits(1).await;
    let second = two.begin_at(both).await;
    assert_eq!(second.len(), 1, "only the other job starts");
    for t in first.into_iter().chain(second) {
        t.await.unwrap();
    }
    assert_eq!(
        two.round_at(both).await,
        0,
        "a skipped due time does not come back"
    );
    assert_eq!(two.round_at(both + FIVE).await, 1);
    let slow: Vec<String> = records(&w, &seed)
        .await
        .into_iter()
        .filter(|r| r.starts_with("slow"))
        .collect();
    assert_eq!(
        slow,
        [
            // The test's clock passed the first due time before the first round.
            "slow missed",
            "slow succeeded 200",
            "slow skipped still_running",
            "slow succeeded 200"
        ]
    );
    assert_eq!(app.hits(), 3);
}

/// Done when: the timeout. The connection is closed, and the job goes on with its next due time.
/// A failing answer, a redirect and no answer are failures.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn timeouts_and_failures_are_recorded() {
    let w = world().await;
    let hangs = App::listen(200, Duration::from_secs(60)).await;
    let seed = app_with_jobs(&w, "acme", "a", &hangs, json!({ "j": every_five("/j", 1) })).await;
    let fails = App::listen(500, Duration::ZERO).await;
    let f = app_with_jobs(&w, "acme", "b", &fails, json!({ "j": every_five("/j", 5) })).await;
    let moved = App::listen(307, Duration::ZERO).await;
    let m = app_with_jobs(&w, "acme", "c", &moved, json!({ "j": every_five("/j", 5) })).await;
    let s = Scene::new(&w);
    let slot = next_slot();
    let started = std::time::Instant::now();
    assert_eq!(s.round_at(slot).await, 3);
    let took = started.elapsed();
    assert!(
        took >= Duration::from_secs(1) && took < Duration::from_secs(5),
        "{took:?}"
    );
    for _ in 0..100 {
        if hangs.cut.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        hangs.cut.load(Ordering::SeqCst),
        1,
        "the request was closed"
    );
    assert_eq!(records(&w, &seed).await, ["j timed_out"]);
    assert_eq!(records(&w, &f).await, ["j failed 500"]);
    assert_eq!(records(&w, &m).await, ["j failed 307"]);
    assert_eq!(moved.hits(), 1, "no redirect is followed");
    assert_eq!(s.round_at(slot + FIVE).await, 3, "no job stays blocked");
}

/// Done when: previews run no jobs, and a replaced deployment stops its schedule, also between the
/// claim and the start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_live_deployment_runs_jobs() {
    let w = world().await;
    let app = App::listen(200, Duration::ZERO).await;
    let a = w.seed_app("acme", "garden", &[]).await.unwrap();
    w.set_upstream(&a, &app.url).await.unwrap();
    let seed = w.seed(&a).unwrap();
    let s = Scene::new(&w);
    let slot = next_slot();
    let jobs = |path: &str| json!({ "j": every_five(path, 5) });
    deploy(&w, &seed, jobs("/preview"), RecordEnv::Preview).await;
    assert_eq!(s.round_at(slot).await, 0);

    deploy(&w, &seed, jobs("/old"), RecordEnv::Live).await;
    let old = s.core.svc.claim_at(10, slot).await.unwrap();
    assert_eq!((old.len(), old[0].path.as_str()), (1, "/old"));
    deploy(&w, &seed, jobs("/new"), RecordEnv::Live).await;
    let gone = StartAnswer::No {
        reason: NotStarted::Gone,
    };
    assert_eq!(s.core.svc.start(&old[0].run).await.unwrap(), gone);
    // The claim of the old one is given up; the next due time runs the new one.
    let done = RunDone {
        run: old[0].run.clone(),
        end: RunEnd::NotStarted {
            reason: NotStarted::Gone,
        },
        duration_ms: 0,
    };
    assert!(s.core.svc.done(&done).await.unwrap().recorded);
    assert!(!s.core.svc.done(&done).await.unwrap().recorded);
    assert_eq!(s.round_at(slot + FIVE).await, 1);
    assert_eq!(app.hits(), 1);
    assert!(app.heads.lock().unwrap()[0].starts_with("POST /new "));

    // A deployment without jobs: the schedule is gone.
    deploy(&w, &seed, json!({}), RecordEnv::Live).await;
    assert_eq!(s.round_at(slot + FIVE * 2).await, 0);
    assert_eq!(
        records(&w, &seed).await,
        ["j not_started gone", "j succeeded 200"]
    );
}

fn key_of(r: &RunRef) -> JobKey {
    JobKey {
        tenant: r.tenant_id,
        app: r.app_id,
        job: r.job.clone(),
    }
}

async fn set_state(w: &World, seed: &AppSeed, state: ruum_core::providers::ProviderState) {
    use ruum_core::providers::{ProviderState, ProviderStatus};
    let typed = &w.state.services.typed_nodes;
    let row = typed.get(seed.tenant, seed.app).await.unwrap().unwrap();
    let status = ProviderStatus {
        node_id: seed.app,
        state,
        generation: row.generation + 1,
        observed_version_id: None,
        reason: (state == ProviderState::Suspended).then(|| "over_quota".into()),
        message: None,
        detail: None,
        export: None,
        at: ruum_core::now(),
    };
    typed.report(seed.tenant, &status).await.unwrap();
    let row = typed.get(seed.tenant, seed.app).await.unwrap().unwrap();
    assert_eq!(row.state, state);
}

/// A claimed run does not start when its app is suspended or put in the trash before the start
/// (Kimi review of R-5, finding 7).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_claimed_run_of_a_suspended_or_trashed_app_does_not_start() {
    let w = world().await;
    let app = App::listen(200, Duration::ZERO).await;
    let jobs = json!({ "j": every_five("/j", 5) });
    let a = app_with_jobs(&w, "acme", "a", &app, jobs.clone()).await;
    let b = app_with_jobs(&w, "acme", "b", &app, jobs.clone()).await;
    let c = app_with_jobs(&w, "acme", "c", &app, jobs).await;
    let svc = JobService::new(&w.state.services);
    let runs = svc.claim_at(10, next_slot()).await.unwrap();
    assert_eq!(runs.len(), 3);
    set_state(&w, &a, ruum_core::providers::ProviderState::Suspended).await;
    let ctx = World::ctx(b.tenant, b.owner);
    let nodes = &w.state.services.nodes;
    nodes.trash(&ctx, b.app, None).await.unwrap();
    for r in runs {
        let answer = svc.start(&r.run).await.unwrap();
        if r.run.app_id == c.app {
            assert!(matches!(answer, StartAnswer::Ready { .. }), "{answer:?}");
            // A started run has an address, and none once the app is in the trash.
            let upstream_url = None;
            let ready = AddressAnswer::Ready { upstream_url };
            assert_eq!(svc.address(&r.run).await.unwrap(), ready);
            let foreign = RunRef {
                tenant_id: ruum_core::TenantId::new(),
                ..r.run.clone()
            };
            let reason = NotStarted::NotClaimed;
            let none = AddressAnswer::No { reason };
            assert_eq!(svc.address(&foreign).await.unwrap(), none);
            nodes
                .trash(&World::ctx(c.tenant, c.owner), c.app, None)
                .await
                .unwrap();
            let reason = NotStarted::Gone;
            let gone = AddressAnswer::No { reason };
            assert_eq!(svc.address(&r.run).await.unwrap(), gone);
        } else {
            let reason = NotStarted::NotClaimed;
            let none = AddressAnswer::No { reason };
            assert_eq!(svc.address(&r.run).await.unwrap(), none);
            let reason = NotStarted::Gone;
            assert_eq!(answer, StartAnswer::No { reason });
        }
    }
}

/// A release while the start wakes the old deployment: the run does not start (Kimi review of
/// R-5, finding 1; the Postgres store also checks it under locks).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_release_during_the_wake_stops_the_start() {
    let c = cold_world(Caps::default()).await;
    let w = &c.w;
    let a = w.seed_app("acme", "garden", &[]).await.unwrap();
    let mut seed = w.seed(&a).unwrap();
    let jobs = json!({ "j": every_five("/j", 30) });
    seed.live = deploy(w, &seed, jobs.clone(), RecordEnv::Live).await;
    c.registry.push(&live_identity(&seed), &image());
    let svc = JobService::new(&w.state.services);
    let run = svc.claim_at(1, next_slot()).await.unwrap().remove(0).run;
    // Shorter than one question to the core waits: the answer would be `ready`.
    c.driver.set_delay(Duration::from_millis(200));
    let (answer, ()) = tokio::join!(svc.start(&run), async {
        tokio::time::sleep(Duration::from_millis(80)).await;
        deploy(w, &seed, jobs, RecordEnv::Live).await;
    });
    let reason = NotStarted::Gone;
    assert_eq!(answer.unwrap(), StartAnswer::No { reason });
}

fn live_identity(seed: &AppSeed) -> WorkloadIdentity {
    WorkloadIdentity {
        tenant: seed.tenant,
        app: seed.app,
        deployment: seed.live,
        environment: Environment::Live,
    }
}

/// Done when: skipped runs while the app is suspended; a trashed app stops its schedule.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn suspended_and_trashed_apps_run_no_jobs() {
    use ruum_core::providers::ProviderState;
    let w = world().await;
    let app = App::listen(200, Duration::ZERO).await;
    let jobs = json!({ "j": every_five("/j", 5) });
    let seed = app_with_jobs(&w, "acme", "garden", &app, jobs).await;
    let s = Scene::new(&w);
    let slot = next_slot();
    for (i, (state, ran)) in [(ProviderState::Suspended, 0), (ProviderState::Ready, 1)]
        .into_iter()
        .enumerate()
    {
        set_state(&w, &seed, state).await;
        let now = slot + FIVE * i as i32;
        assert_eq!(s.round_at(now).await, ran, "{state:?}");
        assert_eq!(s.round_at(now).await, 0, "{state:?}");
    }
    let before = ["j skipped app_suspended", "j succeeded 200"];
    assert_eq!(records(&w, &seed).await, before);

    let ctx = World::ctx(seed.tenant, seed.owner);
    let nodes = &w.state.services.nodes;
    nodes.trash(&ctx, seed.app, None).await.unwrap();
    assert_eq!(s.round_at(slot + FIVE * 2).await, 0);
    w.deliver().await.unwrap();
    assert_eq!(s.round_at(slot + FIVE * 3).await, 0);
    assert_eq!(app.hits(), 1);
    // Restored: its next due time runs, and nothing tells of the ones in the trash.
    nodes
        .restore(&ctx, seed.app, Default::default())
        .await
        .unwrap();
    w.deliver().await.unwrap();
    assert_eq!(s.round_at(slot + FIVE * 4).await, 1);
    let all = records(&w, &seed).await;
    assert_eq!(all[..2], before);
    assert_eq!(all[2..], ["j succeeded 200"]);
}

/// A due time that nobody claimed in time is recorded once, not run late and not piled up; a
/// run that was lost is recorded and not started again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missed_and_lost_runs_are_recorded_once() {
    let w = world().await;
    let app = App::listen(200, Duration::ZERO).await;
    let at = next_slot();
    let daily = format!("{} {} * * *", at.minute(), at.hour());
    let jobs = json!({ "daily": { "schedule": daily, "path": "/daily" } });
    let seed = app_with_jobs(&w, "acme", "garden", &app, jobs).await;
    let s = Scene::new(&w);
    let late = at + time::Duration::days(2) + time::Duration::hours(1);
    assert_eq!(s.round_at(late).await, 0);
    assert_eq!(s.round_at(late).await, 0);
    assert_eq!(records(&w, &seed).await, ["daily missed"]);

    // A replica that stops in the middle of a run: its lease runs out.
    let third = at + time::Duration::days(3);
    let store: Arc<dyn JobStore> = w.state.services.app_jobs.as_ref().unwrap().store.clone();
    let run = s.core.svc.claim_at(1, third).await.unwrap().remove(0).run;
    let short = Duration::from_millis(20);
    let started = store.mark_started(&key_of(&run), run.run_id, short).await;
    assert_eq!(started.unwrap(), Marked::Yes);
    tokio::time::sleep(short * 3).await;
    assert_eq!(s.round_at(third).await, 0);
    assert_eq!(s.round_at(third).await, 0);
    assert_eq!(records(&w, &seed).await, ["daily missed", "daily lost"]);
    assert_eq!(app.hits(), 0);
    assert_eq!(s.round_at(third + time::Duration::days(1)).await, 1);
}

/// One tenant's many due jobs run a few at a time, and do not hold up another tenant's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tenant_has_a_bounded_share_of_the_runs() {
    let w = world().await;
    let app = App::listen(200, Duration::from_millis(500)).await;
    let many: serde_json::Map<String, Value> = (0..10)
        .map(|i| (format!("j{i}"), every_five("/j", 5)))
        .collect();
    let big = app_with_jobs(&w, "big", "garden", &app, Value::Object(many)).await;
    let one = json!({ "j": every_five("/small", 5) });
    let small = app_with_jobs(&w, "small", "garden", &app, one).await;
    let slot = next_slot();
    // Two free places: each tenant gets one.
    let few = Scene::with(
        &w,
        Settings {
            runs: 2,
            ..settings()
        },
    );
    assert_eq!(few.round_at(slot).await, 2);
    assert_eq!(records(&w, &small).await.len(), 1);
    let s = Scene::new(&w);
    assert_eq!(s.round_at(slot).await, TENANT_RUNS as usize);
    // The others waited; none was lost.
    assert_eq!(s.round_at(slot).await, 9 - TENANT_RUNS as usize);
    assert_eq!(records(&w, &big).await.len(), 10);
}

/// The core's routes over HTTP: only the scheduler's credential, never an app's token, and none on
/// a core without jobs. The whole scheduler runs over them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_routes_take_only_the_schedulers_credential() {
    let w = world().await;
    let app = App::listen(200, Duration::ZERO).await;
    let jobs = json!({ "j": every_five("/j", 5) });
    let seed = app_with_jobs(&w, "acme", "garden", &app, jobs).await;
    // Due since a while: the row of the job is there before the scheduler makes it.
    let store = w.state.services.app_jobs.as_ref().unwrap().store.clone();
    let job = SyncJob {
        job: "j".into(),
        schedule: "*/5 * * * *".into(),
        first_due: next_slot() - FIVE,
    };
    let (tenant, id) = (seed.tenant, seed.app);
    store.sync(tenant, id, seed.live, &[job]).await.unwrap();

    let workload = w.token_for(&seed, seed.live, Env::Live);
    let run = json!({ "tenant_id": seed.tenant, "app_id": seed.app, "job": "j", "run_id": Uuid::now_v7() });
    for route in [CLAIM, START, ADDRESS, "/jobs/alive", DONE] {
        for bearer in [None, Some(workload.as_str()), Some("wrong"), Some("")] {
            let (status, body) = w.core_route(route, bearer, &json!({ "limit": 5 })).await;
            assert_eq!((status, body.as_str()), (401, ""), "{route} {bearer:?}");
        }
    }
    // Positive control: with the credential the core answers, and a made-up run is none.
    let (status, body) = w.core_route(START, Some(TOKEN), &run).await;
    assert_eq!(status, 200);
    assert!(body.contains("not_claimed"), "{body}");
    assert_eq!(app.hits(), 0);

    let http =
        HttpJobCore::new(&format!("http://{}", w.internal), SecretValue::new(TOKEN)).unwrap();
    let task = tokio::spawn(Scheduler::new(w.rt.clone(), Arc::new(http), settings()).run());
    app.until_hits(1).await;
    for _ in 0..100 {
        if !records(&w, &seed).await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    task.abort();
    assert_eq!(records(&w, &seed).await[0], "j succeeded 200");

    let off = World::new().await.unwrap();
    for bearer in [TOKEN, ""] {
        let (status, _) = off
            .core_route(CLAIM, Some(bearer), &json!({ "limit": 5 }))
            .await;
        assert_eq!(status, 401);
    }
}

/// Card INT-COLD for jobs: a due job wakes the app that scaled to zero, waits until it listens,
/// and a long run keeps its sandbox awake.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_due_job_wakes_a_sleeping_app() {
    let c = cold_world(Caps::default()).await;
    let w = &c.w;
    let a = w.seed_app("acme", "garden", &[]).await.unwrap();
    let seed = w.seed(&a).unwrap();
    let jobs = json!({ "j": every_five("/j", 30) });
    let live = deploy(w, &seed, jobs, RecordEnv::Live).await;
    let identity = WorkloadIdentity {
        tenant: seed.tenant,
        app: seed.app,
        deployment: live,
        environment: Environment::Live,
    };
    c.registry.push(&identity, &image());
    let s = Scene::new(w);
    let slot = next_slot();
    // The first run starts the app.
    assert_eq!(s.round_at(slot).await, 1);
    assert_eq!(c.ports.hits(), 1);
    scaled_to_zero(&c).await;
    // The wake takes longer than one question to the core waits, and the app listens later still.
    c.driver.set_delay(Duration::from_millis(900));
    c.ports.listen_after(Duration::from_millis(400));
    let wakes = c.driver.wakes();
    assert_eq!(s.round_at(slot + FIVE).await, 1);
    let woken = c.driver.wakes() - wakes;
    let all = records(w, &seed).await;
    assert_eq!(c.ports.hits(), 2, "{woken} wakes, {all:?}");
    assert_eq!(woken, 1, "{all:?}");
    assert_eq!(
        records(w, &seed).await,
        ["j succeeded 200", "j succeeded 200"]
    );

    // A wake that takes too long: the run is given up, and the app is not called.
    scaled_to_zero(&c).await;
    c.driver.set_delay(Duration::from_secs(4));
    let hasty = Scene::with(
        w,
        Settings {
            wake_limit: Duration::from_millis(500),
            ..settings()
        },
    );
    assert_eq!(hasty.round_at(slot + FIVE * 2).await, 1);
    assert_eq!(c.ports.hits(), 2);
    assert_eq!(records(w, &seed).await[2], "j not_started starting");
}

/// A run longer than the idle time of the sandbox: the scheduler keeps it awake.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_run_keeps_its_sandbox_awake() {
    use ruum_core::runtime::{InstanceState, RuntimeDriver};
    let c = cold_world(Caps::default()).await;
    let w = &c.w;
    // The app works for 2.5 s; its sandbox sleeps after 0.8 s without a request.
    let app = App::listen(200, Duration::from_millis(2500)).await;
    let jobs = json!({ "j": every_five("/j", 30) });
    let seed = app_with_jobs(w, "acme", "garden", &app, jobs).await;
    let identity = WorkloadIdentity {
        tenant: seed.tenant,
        app: seed.app,
        deployment: seed.live,
        environment: Environment::Live,
    };
    c.registry.push(&identity, &image());
    let s = Scene::with(
        w,
        Settings {
            alive_every: Duration::from_millis(200),
            ..settings()
        },
    );
    let tasks = s.begin_at(next_slot()).await;
    assert_eq!(tasks.len(), 1);
    app.until_hits(1).await;
    tokio::time::sleep(Duration::from_millis(1800)).await;
    let ids = c.driver.instances_of(&identity).await.unwrap();
    assert_eq!(ids.len(), 1);
    let state = c.driver.status(seed.tenant, ids[0]).await.unwrap().state;
    assert_eq!(state, InstanceState::Running);
    for t in tasks {
        t.await.unwrap();
    }
    assert_eq!(c.driver.wakes(), 0);
    assert_eq!(records(w, &seed).await, ["j succeeded 200"]);
}

/// Kimi's independent review of R-5, finding 1: the app's sandbox ends before it listens, and its
/// address goes to a sandbox of another tenant. The scheduler asks for the address before each
/// try, so the other sandbox gets nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_address_that_went_to_another_sandbox_is_not_called() {
    let w = world().await;
    let app = App::listen(200, Duration::ZERO).await;
    let a = w.seed_app("acme", "garden", &[]).await.unwrap();
    let mut seed = w.seed(&a).unwrap();
    let jobs = json!({ "j": every_five("/j", 5) });
    seed.live = deploy(&w, &seed, jobs, RecordEnv::Live).await;
    let slot = next_slot();
    for (i, answer) in [
        AddressAnswer::Ready {
            upstream_url: Some(app.url.clone()),
        },
        AddressAnswer::No {
            reason: NotStarted::Gone,
        },
    ]
    .into_iter()
    .enumerate()
    {
        let s = Scene::new(&w);
        let (port, socket) = held_port();
        let socket = Mutex::new(Some(socket));
        let other: Arc<Mutex<Option<App>>> = Arc::default();
        let theirs = other.clone();
        *s.core.addresses.lock().unwrap() = Some(Box::new(move |n, _| {
            if n == 0 {
                // Refuses: the app does not listen yet.
                let upstream_url = Some(format!("http://127.0.0.1:{port}"));
                return AddressAnswer::Ready { upstream_url };
            }
            if let Some(socket) = socket.lock().unwrap().take() {
                let app = App::serve(socket.listen(16).unwrap(), 200, Duration::ZERO);
                *theirs.lock().unwrap() = Some(app);
            }
            answer.clone()
        }));
        assert_eq!(s.round_at(slot + FIVE * i as i32).await, 1);
        assert_eq!(s.core.asked.load(Ordering::SeqCst), 2);
        let other = other
            .lock()
            .unwrap()
            .take()
            .expect("the address was reused");
        assert_eq!(other.hits(), 0, "another tenant's sandbox got the request");
    }
    assert_eq!(app.hits(), 1);
    assert_eq!(
        records(&w, &seed).await,
        ["j succeeded 200", "j not_started gone"]
    );
}

/// Kimi's independent review of R-5, finding 2: when the core has ended a run that goes on (its
/// replica stood still for longer than the lease), the replica closes the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_that_the_core_ended_is_closed() {
    let w = world().await;
    let app = App::listen(200, Duration::from_secs(60)).await;
    let jobs = json!({ "j": every_five("/j", 30) });
    let seed = app_with_jobs(&w, "acme", "garden", &app, jobs).await;
    let s = Scene::with(
        &w,
        Settings {
            alive_every: Duration::from_millis(200),
            ..settings()
        },
    );
    let tasks = s.begin_at(next_slot()).await;
    app.until_hits(1).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(app.cut.load(Ordering::SeqCst), 0, "an open run goes on");
    // The core gives the run up.
    let id = {
        let head = app.heads.lock().unwrap()[0].clone();
        let id = head
            .lines()
            .find_map(|l| l.strip_prefix("ruum-request-id: "));
        Uuid::parse_str(id.unwrap()).unwrap()
    };
    let run = RunRef {
        tenant_id: seed.tenant,
        app_id: seed.app,
        job: "j".into(),
        run_id: id,
    };
    let end = RunDone {
        run,
        end: RunEnd::NoAnswer,
        duration_ms: 1,
    };
    assert!(s.core.svc.done(&end).await.unwrap().recorded);
    for t in tasks {
        let ended = tokio::time::timeout(Duration::from_secs(5), t).await;
        ended.expect("the request stayed open").unwrap();
    }
    for _ in 0..100 {
        if app.cut.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(app.cut.load(Ordering::SeqCst), 1);
    assert_eq!(records(&w, &seed).await, ["j no_answer"], "recorded once");
}

/// Kimi's review of the integrated run 41, finding 1: a usage cap (card I-8) stops the sandboxes of
/// its space, and no step of a job starts one again: not the start of a claimed run, not the
/// address of a started one, and not the sign of life of a run that goes on. The level alone
/// answers, also before the app has its `suspended` state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_never_wakes_a_space_over_its_usage_cap() {
    use ruum_core::runtime::{InstanceState, RuntimeDriver};
    use ruum_core::usage::caps::{MeterCaps, UsageCaps};
    use ruum_core::usage::{Charged, Meter, UsageEvent, UsageParts, UsageService};
    let c = cold_world(Caps::default()).await;
    let w = &c.w;
    let app = App::listen(200, Duration::ZERO).await;
    let job = every_five("/j", 30);
    let jobs = json!({ "a": job.clone(), "b": job });
    let seed = app_with_jobs(w, "acme", "garden", &app, jobs).await;
    let identity = live_identity(&seed);
    c.registry.push(&identity, &image());
    let mut services = w.state.services.clone();
    let open = JobService::new(&services);
    let runs = open.claim_at(10, next_slot()).await.unwrap();
    let [started, waiting] = &runs[..] else {
        panic!("{runs:?}")
    };
    let mut answer = open.start(&started.run).await.unwrap();
    for _ in 0..100 {
        if !matches!(answer, StartAnswer::Wait { .. }) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        answer = open.start(&started.run).await.unwrap();
    }
    assert!(matches!(answer, StartAnswer::Ready { .. }), "{answer:?}");
    assert!(open.alive(&started.run).await.unwrap());

    // The space passes its cap.
    let event = UsageEvent {
        tenant: seed.tenant,
        app: seed.app,
        deployment: None,
        charged: Charged::App,
        meter: Meter::EgressBytes,
        quantity: 1,
        at: ruum_core::now(),
    };
    services.apps.usage().record(event).await.unwrap();
    services.usage.flush().await;
    let store = services.usage.store().clone();
    let capped = UsageService::new(UsageParts::new(store), services.apps.clone()).with_caps(|_| {
        let space = MeterCaps {
            egress_bytes: Some(1),
            ..MeterCaps::OFF
        };
        UsageCaps {
            space,
            ..UsageCaps::OFF
        }
    });
    capped.enforce(ruum_core::now()).await.unwrap();
    let running = async || {
        let mut n = 0;
        for id in c.driver.instances_of(&identity).await.unwrap() {
            let state = c.driver.status(seed.tenant, id).await.unwrap().state;
            n += usize::from(matches!(
                state,
                InstanceState::Running | InstanceState::Starting
            ));
        }
        n
    };
    // The usage service of this world has no driver (`caps_stop_previews_first` in ruum-core
    // covers the stop), so the test stops the sandbox as the cap does.
    for id in c.driver.instances_of(&identity).await.unwrap() {
        c.driver.stop(seed.tenant, id).await.unwrap();
    }
    assert_eq!(running().await, 0);
    // The app's state is put back, so the level alone answers.
    services.usage.enforce(ruum_core::now()).await.unwrap();
    services.usage = Arc::new(capped);
    let over = JobService::new(&services);
    let reason = NotStarted::OverLimit;
    let no = StartAnswer::No { reason };
    assert_eq!(over.start(&waiting.run).await.unwrap(), no);
    let no = AddressAnswer::No { reason };
    assert_eq!(over.address(&started.run).await.unwrap(), no);
    assert!(!over.alive(&started.run).await.unwrap());
    assert_eq!(running().await, 0, "and nothing starts it again");
}

/// Backlog T-471: an app that was suspended or put in the trash after the start of a run gets no
/// sandbox again from the run's sign of life, and a replaced deployment neither. The run itself
/// may finish.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_keeps_no_sandbox_of_a_stopped_app() {
    use ruum_core::providers::ProviderState;
    use ruum_core::runtime::{InstanceState, RuntimeDriver};
    #[derive(Debug, PartialEq)]
    enum After {
        Nothing,
        Suspended,
        Trashed,
    }
    for after in [After::Nothing, After::Suspended, After::Trashed] {
        let c = cold_world(Caps::default()).await;
        let w = &c.w;
        let app = App::listen(200, Duration::ZERO).await;
        let jobs = json!({ "j": every_five("/j", 30) });
        let seed = app_with_jobs(w, "acme", "garden", &app, jobs).await;
        let identity = live_identity(&seed);
        c.registry.push(&identity, &image());
        let svc = JobService::new(&w.state.services);
        let run = svc.claim_at(1, next_slot()).await.unwrap().remove(0).run;
        let mut answer = svc.start(&run).await.unwrap();
        for _ in 0..100 {
            if !matches!(answer, StartAnswer::Wait { .. }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            answer = svc.start(&run).await.unwrap();
        }
        assert!(matches!(answer, StartAnswer::Ready { .. }), "{answer:?}");
        match after {
            After::Nothing => {}
            After::Suspended => set_state(w, &seed, ProviderState::Suspended).await,
            After::Trashed => {
                let ctx = World::ctx(seed.tenant, seed.owner);
                let nodes = &w.state.services.nodes;
                nodes.trash(&ctx, seed.app, None).await.unwrap();
            }
        }
        for id in c.driver.instances_of(&identity).await.unwrap() {
            c.driver.stop(seed.tenant, id).await.unwrap();
        }
        assert!(
            svc.alive(&run).await.unwrap(),
            "{after:?}: the run may finish"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut running = 0;
        for id in c.driver.instances_of(&identity).await.unwrap() {
            let state = c.driver.status(seed.tenant, id).await.unwrap().state;
            running += usize::from(state == InstanceState::Running);
        }
        // The control: the sign of life of an app that serves starts its sandbox again.
        assert_eq!(running, usize::from(after == After::Nothing), "{after:?}");
    }
}

/// Backlog T-471: a replica that stood still between the core's answer and the connection, for
/// longer than the connect limit, does not use the address any more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_address_from_before_a_standstill_is_not_called() {
    let w = world().await;
    let app = App::listen(200, Duration::ZERO).await;
    let jobs = json!({ "j": every_five("/j", 5) });
    let seed = app_with_jobs(&w, "acme", "garden", &app, jobs).await;
    let limit = Duration::from_millis(500);
    let short = Settings {
        connect_limit: limit,
        ..settings()
    };
    let slot = next_slot();
    for (i, (stands, hits)) in [(Duration::ZERO, 1), (limit * 2, 1)]
        .into_iter()
        .enumerate()
    {
        let s = Scene::with(&w, short);
        *s.core.addresses.lock().unwrap() = Some(Box::new(move |_, answer| {
            // Blocks the task itself, so the answer is there and the limit has passed.
            std::thread::sleep(stands);
            answer
        }));
        assert_eq!(s.round_at(slot + FIVE * i as i32).await, 1);
        assert_eq!(app.hits(), hits, "after {stands:?}");
    }
    assert_eq!(
        records(&w, &seed).await,
        ["j succeeded 200", "j not_started error"]
    );
}

/// Backlog T-473: a panic in a round of the scheduler ends that round, not the scheduler.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_panic_does_not_end_the_scheduler() {
    struct PanicsOnce(AtomicUsize);
    #[async_trait]
    impl JobCore for PanicsOnce {
        async fn claim(&self, _: u32) -> CoreResult<Vec<JobRun>> {
            assert!(self.0.fetch_add(1, Ordering::SeqCst) > 0, "a test panic");
            Ok(Vec::new())
        }
        async fn start(&self, _: &RunRef) -> CoreResult<StartAnswer> {
            Err(CoreError("no runs".into()))
        }
        async fn address(&self, _: &RunRef) -> CoreResult<AddressAnswer> {
            Err(CoreError("no runs".into()))
        }
        async fn alive(&self, _: &RunRef) -> CoreResult<bool> {
            Err(CoreError("no runs".into()))
        }
        async fn done(&self, _: &RunDone) -> CoreResult<DoneAnswer> {
            Err(CoreError("no runs".into()))
        }
    }
    let w = world().await;
    let core = Arc::new(PanicsOnce(AtomicUsize::new(0)));
    let task = tokio::spawn(Scheduler::new(w.rt.clone(), core.clone(), settings()).run());
    for _ in 0..100 {
        if core.0.load(Ordering::SeqCst) > 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        core.0.load(Ordering::SeqCst) > 2,
        "the panic ended the scheduler"
    );
    task.abort();
}

/// Backlog T-472: each time that due times pass without a run is counted (and logged), also when
/// a younger due time of the job starts one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missed_due_times_are_counted() {
    let w = world().await;
    let app = App::listen(200, Duration::ZERO).await;
    let jobs = json!({ "j": every_five("/j", 5) });
    let seed = app_with_jobs(&w, "acme", "garden", &app, jobs).await;
    let s = Scene::new(&w);
    let count = || w.state.services.app_jobs.as_ref().unwrap().missed_count();
    let slot = next_slot();
    assert_eq!(s.round_at(slot).await, 1);
    assert_eq!(count(), 0, "a due time in time is not missed");
    // Two due times at once: the older one is missed, the younger one runs.
    assert_eq!(s.round_at(slot + FIVE * 2).await, 1);
    assert_eq!(count(), 1);
    let all = records(&w, &seed).await;
    assert_eq!(all, ["j succeeded 200", "j missed", "j succeeded 200"]);
}

/// The stop signal: a run that goes on ends with its record, and a run that is due then is left for
/// another replica, which starts it once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scheduler_that_stops_claims_nothing_and_lets_its_run_end() {
    let w = world().await;
    let app = App::listen(200, Duration::from_millis(1000)).await;
    let jobs = json!({ "nightly": every_five("/nightly", 30) });
    let seed = app_with_jobs(&w, "acme", "garden", &app, jobs).await;
    let (stop, stopped) = stop_pair();
    let one = Scene::until(&w, settings(), stopped);
    let slot = next_slot();
    *one.core.now.lock().unwrap() = slot;
    let running = tokio::spawn(one.scheduler.clone().run());
    app.until_hits(1).await;

    stop.stop();
    *one.core.now.lock().unwrap() = slot + FIVE;
    tokio::time::timeout(Duration::from_secs(2), running)
        .await
        .expect("the loop ends at the signal")
        .unwrap();
    assert_eq!(app.cut.load(Ordering::SeqCst), 0);
    tokio::time::timeout(Duration::from_secs(5), one.scheduler.idle())
        .await
        .expect("the run ends");
    assert_eq!(records(&w, &seed).await, ["nightly succeeded 200"]);
    assert_eq!(app.hits(), 1);

    assert_eq!(Scene::new(&w).round_at(slot + FIVE).await, 1);
    assert_eq!(app.hits(), 2);
}

/// A run that is claimed but waits for its sandbox when the process stops is not reported as an
/// error: its claim runs out and another replica starts it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_that_did_not_start_is_left_to_another_replica() {
    let w = world().await;
    let app = App::listen(200, Duration::ZERO).await;
    let jobs = json!({ "nightly": every_five("/nightly", 30) });
    let seed = app_with_jobs(&w, "acme", "garden", &app, jobs).await;
    let (stop, stopped) = stop_pair();
    let core = Arc::new(AlwaysWaking {
        svc: JobService::new(&w.state.services),
        now: next_slot(),
        started: AtomicUsize::new(0),
        done: AtomicUsize::new(0),
    });
    let scheduler = Scheduler::with_stop(w.rt.clone(), core.clone(), settings(), stopped);
    let tasks = scheduler.round().await.unwrap();
    assert_eq!(tasks.len(), 1);
    tokio::time::sleep(Duration::from_millis(200)).await;
    stop.stop();
    tokio::time::timeout(Duration::from_secs(2), scheduler.idle())
        .await
        .expect("it does not wait for the sandbox");
    assert_eq!(core.done.load(Ordering::SeqCst), 0, "no end is reported");
    assert_eq!(app.hits(), 0);

    // Its claim is still open (`ruum_core::apps::jobs::tests`: what comes when it runs out).
    assert!(records(&w, &seed).await.is_empty());
}

/// A run that was claimed just before the stop signal is not started after it. One thread, so the
/// task of the run begins only when the test waits, after the signal.
#[tokio::test]
async fn a_claimed_run_is_not_started_after_the_stop() {
    let w = world().await;
    let app = App::listen(200, Duration::ZERO).await;
    let jobs = json!({ "nightly": every_five("/nightly", 30) });
    let seed = app_with_jobs(&w, "acme", "garden", &app, jobs).await;
    let (stop, stopped) = stop_pair();
    let core = Arc::new(AlwaysWaking {
        svc: JobService::new(&w.state.services),
        now: next_slot(),
        started: AtomicUsize::new(0),
        done: AtomicUsize::new(0),
    });
    let scheduler = Scheduler::with_stop(w.rt.clone(), core.clone(), settings(), stopped);
    let tasks = scheduler.round().await.unwrap();
    assert_eq!(tasks.len(), 1);
    stop.stop();
    for t in tasks {
        t.await.unwrap();
    }
    assert_eq!(
        core.started.load(Ordering::SeqCst),
        0,
        "the core is not asked"
    );
    assert_eq!(core.done.load(Ordering::SeqCst), 0, "no end is reported");
    assert!(records(&w, &seed).await.is_empty());
}

/// The core whose sandboxes never come up.
struct AlwaysWaking {
    svc: JobService,
    now: OffsetDateTime,
    started: AtomicUsize,
    done: AtomicUsize,
}

#[async_trait]
impl JobCore for AlwaysWaking {
    async fn claim(&self, limit: u32) -> CoreResult<Vec<JobRun>> {
        core(self.svc.claim_at(limit, self.now).await)
    }
    async fn start(&self, _: &RunRef) -> CoreResult<StartAnswer> {
        self.started.fetch_add(1, Ordering::SeqCst);
        Ok(StartAnswer::Wait {
            reason: NotStarted::Starting,
        })
    }
    async fn address(&self, r: &RunRef) -> CoreResult<AddressAnswer> {
        core(self.svc.address(r).await)
    }
    async fn alive(&self, r: &RunRef) -> CoreResult<bool> {
        core(self.svc.alive(r).await)
    }
    async fn done(&self, d: &RunDone) -> CoreResult<DoneAnswer> {
        self.done.fetch_add(1, Ordering::SeqCst);
        core(self.svc.done(d).await)
    }
}

/// The listener of a runtime API that stops: a request that runs gets its answer, an unused
/// connection closes, and nobody new gets in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_runtime_api_that_stops_closes_its_connections() {
    let w = world().await;
    let (stop, stopped) = stop_pair();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let limit = Duration::from_secs(5);
    let server = tokio::spawn(ruum_runtime_api::serve_until(
        l,
        w.rt.clone(),
        stopped,
        limit,
    ));
    let mut unused = tokio::net::TcpStream::connect(addr).await.unwrap();
    let ask = b"GET /healthz HTTP/1.1\r\nHost: runtime\r\n\r\n";
    unused.write_all(ask).await.unwrap();
    let mut first = [0u8; 9];
    unused.read_exact(&mut first).await.unwrap();
    assert_eq!(&first, b"HTTP/1.1 ");

    stop.stop();
    let mut rest = Vec::new();
    tokio::time::timeout(limit, unused.read_to_end(&mut rest))
        .await
        .expect("the unused connection closes")
        .unwrap();
    assert_eq!(server.await.unwrap().unwrap(), Cut::default());
    assert!(tokio::net::TcpStream::connect(addr).await.is_err());
}
