use super::*;
use crate::apps::plan::AppPlanLimits;
use serde_json::json;

fn manifest(jobs: Value) -> Value {
    json!({ "runtime": "node22", "start": "node s.js", "jobs": jobs })
}

fn plan() -> AppPlanLimits {
    AppPlanLimits::of(crate::tenants::Plan::Team)
}

#[test]
fn a_manifest_says_what_is_wrong_with_a_schedule() {
    let check = |schedule: &str| {
        let m = manifest(json!({ "a_job": { "schedule": schedule, "path": "/jobs/a" } }));
        let r = crate::apps::manifest::validate(&m, &plan());
        r.problems
            .into_iter()
            .map(|p| (p.pointer, p.code))
            .collect::<Vec<_>>()
    };
    let at = |code: &str| vec![("/jobs/a_job/schedule".to_owned(), code.to_owned())];
    for good in [
        "0 3 * * *",
        "*/5 * * * *",
        "0,30 8-18 * * 1-5",
        "0 0 29 2 *",
    ] {
        assert_eq!(check(good), vec![], "{good}");
    }
    for often in ["* * * * *", "*/4 * * * *", "0,3 * * * *", "0,59 * * * *"] {
        assert_eq!(check(often), at("schedule_too_often"), "{often}");
    }
    for bad in ["61 * * * *", "0 24 * * *", "0 0 31 2 *", "*/0 * * * *"] {
        assert_eq!(check(bad), at("schedule_invalid"), "{bad}");
    }
    assert_eq!(check("@daily"), at("schema"));
    // As long as its row takes, and one more.
    let long = |n: usize| format!("0 3 * * {}", "1,".repeat(n / 2 - 5) + "1");
    assert_eq!(long(MAX_SCHEDULE_CHARS).len(), MAX_SCHEDULE_CHARS - 1);
    assert_eq!(check(&long(MAX_SCHEDULE_CHARS)), vec![]);
    assert_eq!(check(&long(MAX_SCHEDULE_CHARS + 2)), at("schedule_invalid"));
}

#[test]
fn a_manifest_has_at_most_ten_jobs() {
    let jobs = |n: usize| {
        let all: serde_json::Map<String, Value> = (0..n)
            .map(|i| {
                let job = json!({ "schedule": "0 3 * * *", "path": "/x" });
                (format!("j{i}"), job)
            })
            .collect();
        crate::apps::manifest::validate(&manifest(Value::Object(all)), &plan()).valid
    };
    assert!(jobs(MAX_JOBS_PER_APP));
    assert!(!jobs(MAX_JOBS_PER_APP + 1));
}

#[test]
fn jobs_need_a_scheduler() {
    use crate::apps::deployments::{DeployFeatures, fail_closed};
    let m = manifest(json!({ "a": { "schedule": "0 3 * * *", "path": "/a" } }));
    let base = DeployFeatures {
        node22: true,
        secrets: true,
        ..DeployFeatures::default()
    };
    assert!(fail_closed(&m, base).is_err());
    assert!(fail_closed(&m, DeployFeatures { jobs: true, ..base }).is_ok());
    // An app without jobs needs none.
    assert!(fail_closed(&manifest(json!({})), base).is_ok());
}

#[test]
fn entries_that_break_the_rules_do_not_run() {
    let jobs = jobs_of(&json!({
        "ok": { "schedule": "0 3 * * *", "path": "/ok", "timeout_seconds": 5000 },
        "often": { "schedule": "* * * * *", "path": "/x" },
        "never": { "schedule": "0 0 31 2 *", "path": "/x" },
        "relative": { "schedule": "0 3 * * *", "path": "x" },
        "default": { "schedule": "0 3 * * *", "path": "/d" },
    }));
    let got: Vec<_> = jobs.iter().map(|j| (j.name.as_str(), j.timeout)).collect();
    assert_eq!(got, [("default", DEFAULT_TIMEOUT), ("ok", MAX_TIMEOUT)]);
}

#[test]
fn the_credential_is_checked() {
    let store = || Arc::new(store::MemoryJobStore::default());
    let (token, other) = ("a".repeat(MIN_TOKEN_BYTES), "b".repeat(MIN_TOKEN_BYTES));
    let jobs = AppJobs::new(store(), SecretValue::new(token.clone())).unwrap();
    assert!(jobs.admits(&token));
    for bad in ["", other.as_str(), &token[1..]] {
        assert!(!jobs.admits(bad));
    }
    assert!(AppJobs::new(store(), SecretValue::new(&token[1..])).is_none());
    // Off: nobody is admitted.
    assert!(!JobService::new(&Services::in_memory()).admits(""));
}

/// Kimi review of R-5, finding 4: a record that the logs refuse stays and is written later.
#[tokio::test]
async fn a_record_waits_for_the_logs() {
    use crate::usage::{UsageEvent, UsageSink};
    struct Down;
    #[async_trait::async_trait]
    impl UsageSink for Down {
        async fn record(&self, _: UsageEvent) -> Result<()> {
            Err(Error::Internal("metering is down".into()))
        }
    }
    let mut s = Services::in_memory();
    let good = s.telemetry.clone();
    let keys = (*s.tenant_keys).clone();
    s.telemetry = Arc::new(crate::telemetry::query::TelemetryService::memory(
        keys,
        Arc::new(Down),
        None,
    ));
    let retry = Duration::from_millis(300);
    let mut store = store::MemoryJobStore::default();
    store.record_retry = retry;
    let store = Arc::new(store);
    let token = SecretValue::new("a".repeat(MIN_TOKEN_BYTES));
    s.set_app_jobs(AppJobs::new(store.clone(), token).unwrap());
    let key = JobKey {
        tenant: TenantId::new(),
        app: NodeId::new(),
        job: "j".into(),
    };
    let slot = crate::now();
    let job = SyncJob {
        job: "j".into(),
        schedule: "*/5 * * * *".into(),
        first_due: slot,
    };
    let dep = Uuid::now_v7();
    store.sync(key.tenant, key.app, dep, &[job]).await.unwrap();
    let due = store.due(slot, 1, 1, None).await.unwrap().0.remove(0);
    let run = NewRun {
        due,
        slot,
        next: slot + time::Duration::minutes(5),
        run: Uuid::now_v7(),
        lease: CLAIM_LEASE,
        tenant_runs: 1,
        record: None,
    };
    assert!(store.claim(&run).await.unwrap());
    let done = RunDone {
        run: RunRef {
            tenant_id: key.tenant,
            app_id: key.app,
            job: "j".into(),
            run_id: run.run,
        },
        end: RunEnd::Answered { status: 200 },
        duration_ms: 1,
    };
    let svc = JobService::new(&s);
    assert!(svc.done(&done).await.unwrap().recorded);
    assert_eq!(svc.publish().await.unwrap(), 1);
    let filter = crate::telemetry::TelemetryFilter::app(key.app);
    let logs = || async { good.store().read(key.tenant, &filter).await.unwrap().logs };
    assert!(logs().await.is_empty());
    // The logs are back; the run is not ended twice.
    s.telemetry = good.clone();
    let svc = JobService::new(&s);
    assert!(!svc.done(&done).await.unwrap().recorded);
    tokio::time::sleep(retry * 2).await;
    svc.publish().await.unwrap();
    svc.publish().await.unwrap();
    assert_eq!(logs().await.len(), 1);
}

/// Backlog T-473: a panic in a round of the writer ends that round, not the writer.
#[tokio::test]
async fn a_panic_does_not_end_the_writer_of_records() {
    use crate::usage::{UsageEvent, UsageSink};
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct PanicsOnce(AtomicUsize);
    #[async_trait::async_trait]
    impl UsageSink for PanicsOnce {
        async fn record(&self, _: UsageEvent) -> Result<()> {
            assert!(self.0.fetch_add(1, Ordering::SeqCst) > 0, "a test panic");
            Ok(())
        }
    }
    let mut s = Services::in_memory();
    let keys = (*s.tenant_keys).clone();
    let meter = Arc::new(PanicsOnce(AtomicUsize::new(0)));
    let logs = crate::telemetry::query::TelemetryService::memory(keys, meter.clone(), None);
    s.telemetry = Arc::new(logs);
    let mut store = store::MemoryJobStore::default();
    store.record_retry = Duration::from_millis(50);
    let store = Arc::new(store);
    let token = SecretValue::new("a".repeat(MIN_TOKEN_BYTES));
    s.set_app_jobs(AppJobs::new(store.clone(), token).unwrap());
    let (tenant, app, slot) = (TenantId::new(), NodeId::new(), crate::now());
    let job = SyncJob {
        job: "j".into(),
        schedule: "*/5 * * * *".into(),
        first_due: slot,
    };
    let dep = Uuid::now_v7();
    store.sync(tenant, app, dep, &[job]).await.unwrap();
    let due = store.due(slot, 1, 1, None).await.unwrap().0.remove(0);
    let next = slot + time::Duration::minutes(5);
    let record = no_run(&due, slot, "missed", None);
    let kept = store.advance(&due, next, false, Some(&record)).await;
    assert!(kept.unwrap());
    let writer = tokio::spawn(JobService::new(&s).publish_forever());
    let jobs = s.app_jobs.clone().unwrap();
    for _ in 0..100 {
        if meter.0.load(Ordering::SeqCst) > 1 {
            break;
        }
        jobs.records.notify_one();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!writer.is_finished(), "the panic ended the writer");
    assert_eq!(
        meter.0.load(Ordering::SeqCst),
        2,
        "the record was not tried again"
    );
    writer.abort();
}

/// Backlog T-473: a record that the logs refuse a few times costs the app one record.
#[tokio::test]
async fn a_record_that_is_tried_again_is_metered_once() {
    use crate::telemetry::memory::MemoryTelemetryStore;
    use crate::telemetry::{ClassifiedBatch, TelemetryFilter, TelemetryStore, query, raw_copy};
    use crate::usage::{Charged, MemoryUsageSink, Meter};
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Refuses(AtomicUsize, MemoryTelemetryStore);
    #[async_trait::async_trait]
    impl TelemetryStore for Refuses {
        async fn write(&self, i: &SourceIdentity, b: ClassifiedBatch) -> Result<()> {
            if self.0.fetch_add(1, Ordering::SeqCst) < 3 {
                return Err(Error::Internal("the logs are down".into()));
            }
            self.1.write(i, b).await
        }
        async fn raw_record(
            &self,
            t: TenantId,
            a: NodeId,
            r: &raw_copy::RecordId,
        ) -> Result<Option<String>> {
            self.1.raw_record(t, a, r).await
        }
        async fn raw_record_source(
            &self,
            t: TenantId,
            a: NodeId,
            r: &raw_copy::RecordId,
        ) -> Result<Option<SourceIdentity>> {
            self.1.raw_record_source(t, a, r).await
        }
        async fn read(&self, t: TenantId, f: &TelemetryFilter) -> Result<ClassifiedBatch> {
            self.1.read(t, f).await
        }
        async fn read_visit_logs(
            &self,
            t: TenantId,
            q: &crate::telemetry::VisitLogsQuery,
        ) -> Result<crate::telemetry::VisitLogs> {
            self.1.read_visit_logs(t, q).await
        }
        async fn expire_logs(&self, t: TenantId, before: OffsetDateTime) -> Result<()> {
            self.1.expire_logs(t, before).await
        }
    }
    let s = Services::in_memory();
    let usage = Arc::new(MemoryUsageSink::default());
    let logs = query::TelemetryService::new(
        Arc::new(Refuses(AtomicUsize::new(0), MemoryTelemetryStore::new())),
        Arc::new(crate::telemetry::classes::MemoryFieldStore::new(None)),
        (*s.tenant_keys).clone(),
        usage.clone(),
    );
    let source = SourceIdentity {
        tenant: TenantId::new(),
        app: NodeId::new(),
        deployment: Uuid::now_v7(),
        environment: crate::runtime::Environment::Live,
    };
    let record = JobRecord {
        deployment: source.deployment,
        job: "j".into(),
        run: Some(Uuid::now_v7()),
        slot: crate::now(),
        outcome: "succeeded".into(),
        reason: None,
        status: Some(200),
        duration_ms: Some(1),
    };
    let total = || {
        usage.total(
            source.tenant,
            source.app,
            Charged::App,
            Meter::TelemetryBytes,
        )
    };
    for _ in 0..3 {
        assert!(
            logs.record_job(source, &record, crate::now())
                .await
                .is_err()
        );
        assert_eq!(total(), 0, "a refused record was metered");
    }
    logs.record_job(source, &record, crate::now())
        .await
        .unwrap();
    assert!(total() > 0, "the record was not metered");
}

/// Kimi re-check of R-5, finding 2: logs that hang hold up neither a claim nor the end of a run,
/// and one round of a slower process does not move a cursor back.
#[tokio::test]
async fn hanging_logs_hold_up_no_claim() {
    use crate::usage::{UsageEvent, UsageSink};
    struct Hangs;
    #[async_trait::async_trait]
    impl UsageSink for Hangs {
        async fn record(&self, _: UsageEvent) -> Result<()> {
            std::future::pending().await
        }
    }
    let mut s = Services::in_memory();
    let keys = (*s.tenant_keys).clone();
    let logs = crate::telemetry::query::TelemetryService::memory(keys, Arc::new(Hangs), None);
    s.telemetry = Arc::new(logs);
    let store = Arc::new(store::MemoryJobStore::default());
    let token = SecretValue::new("a".repeat(MIN_TOKEN_BYTES));
    s.set_app_jobs(AppJobs::new(store.clone(), token).unwrap());
    let (tenant, app, slot) = (TenantId::new(), NodeId::new(), crate::now());
    let job = SyncJob {
        job: "j".into(),
        schedule: "*/5 * * * *".into(),
        first_due: slot,
    };
    let dep = Uuid::now_v7();
    store.sync(tenant, app, dep, &[job]).await.unwrap();
    let due = store.due(slot, 1, 1, None).await.unwrap().0.remove(0);
    let next = slot + time::Duration::minutes(5);
    let record = no_run(&due, slot, "missed", None);
    assert!(
        store
            .advance(&due, next, false, Some(&record))
            .await
            .unwrap()
    );
    let svc = JobService::new(&s);
    let worker = tokio::spawn(svc.clone().publish_forever());
    tokio::time::sleep(Duration::from_millis(100)).await;
    let quick = tokio::time::timeout(Duration::from_secs(1), svc.claim_at(5, slot));
    assert_eq!(
        quick.await.expect("the claim waited for the logs").unwrap(),
        vec![]
    );
    worker.abort();

    let c = Cursor::new();
    c.advance(None, Some(1));
    c.advance(Some(1), Some(2));
    c.advance(None, Some(1));
    assert_eq!(c.get(), Some(2));
}

/// Kimi review 3 of R-5, finding 1: a round whose clock or queue takes too long ends before the
/// runtime API stops waiting, and claims nothing that nobody would get.
#[tokio::test]
async fn a_round_with_a_slow_database_claims_nothing_late() {
    let mut s = Services::in_memory();
    let mut store = store::MemoryJobStore::default();
    store.slow = CLAIM_TIMEOUT * 2;
    let token = SecretValue::new("a".repeat(MIN_TOKEN_BYTES));
    s.set_app_jobs(AppJobs::new(Arc::new(store), token).unwrap());
    let svc = JobService::new(&s);
    let late = READ_LIMIT + Duration::from_secs(2);
    let (clock, queue) = tokio::join!(
        tokio::time::timeout(late, svc.claim(5)),
        tokio::time::timeout(late, svc.claim_at(5, crate::now())),
    );
    assert!(clock.expect("the clock had no limit").is_err());
    assert!(queue.expect("the queue had no limit").is_err());
}

/// Two cores over one store, and a run of each of `jobs`, started with the lease `lease`.
async fn started(
    stores: [Arc<dyn JobStore>; 2],
    (tenant, app, deployment): (TenantId, NodeId, Uuid),
    jobs: &[&str],
    lease: Duration,
) -> ([JobService; 2], Vec<RunRef>) {
    let store = stores[0].clone();
    let slot = crate::now();
    let rows: Vec<SyncJob> = jobs
        .iter()
        .map(|job| SyncJob {
            job: (*job).into(),
            schedule: "*/5 * * * *".into(),
            first_due: slot,
        })
        .collect();
    store.sync(tenant, app, deployment, &rows).await.unwrap();
    let mut refs = Vec::new();
    for due in store.due(slot, 5, 5, None).await.unwrap().0 {
        let run = NewRun {
            slot,
            next: slot + time::Duration::minutes(5),
            run: Uuid::now_v7(),
            lease: CLAIM_LEASE,
            tenant_runs: 5,
            record: None,
            due,
        };
        assert!(store.claim(&run).await.unwrap());
        let key = &run.due.key;
        let started = store.mark_started(key, run.run, lease).await.unwrap();
        assert_eq!(started, Marked::Yes);
        refs.push(RunRef {
            tenant_id: tenant,
            app_id: app,
            job: key.job.clone(),
            run_id: run.run,
        });
    }
    refs.sort_by(|a, b| a.job.cmp(&b.job));
    let services = stores.map(|store| {
        let mut s = Services::in_memory();
        let token = SecretValue::new("a".repeat(MIN_TOKEN_BYTES));
        s.set_app_jobs(AppJobs::new(store, token).unwrap());
        JobService::new(&s)
    });
    (services, refs)
}

/// Kimi's independent review of R-5, finding 2: a run whose lease ran out is not lost while its
/// scheduler renews the lease. Without the scheduler it is lost after its wait, once.
#[tokio::test]
async fn a_run_that_goes_on_is_not_lost() {
    const LEASE: Duration = Duration::from_millis(500);
    let store: Arc<dyn JobStore> = Arc::new(store::MemoryJobStore::default());
    let app = (TenantId::new(), NodeId::new(), Uuid::now_v7());
    let stores = [store.clone(), store.clone()];
    let ([svc, _], refs) = started(stores, app, &["dead", "runs"], LEASE).await;
    let [dead, runs] = &refs[..] else { panic!() };
    let now = crate::now();
    tokio::time::sleep(LEASE + LEASE / 5).await;
    svc.settle(now).await.unwrap();
    // Out of its lease, a run gets no address, but it is not ended yet.
    let reason = NotStarted::NotClaimed;
    let none = AddressAnswer::No { reason };
    assert_eq!(svc.address(dead).await.unwrap(), none);
    let open = store.run(&key_of_ref(dead), dead.run_id).await.unwrap();
    assert!(open.is_some_and(|o| o.expired));
    assert!(svc.alive(runs).await.unwrap());
    tokio::time::sleep(LEASE + LEASE / 5).await;
    svc.settle(now).await.unwrap();
    svc.settle(now).await.unwrap();
    assert!(svc.alive(runs).await.unwrap());
    assert!(!svc.alive(dead).await.unwrap());
    let records = store.take_records(10, 10, None).await.unwrap().0;
    let got: Vec<_> = records
        .iter()
        .map(|r| (r.record.run, r.record.outcome.as_str()))
        .collect();
    assert_eq!(got, [(Some(dead.run_id), "lost")]);
}

/// Kimi's re-check of R-5, finding 1: the replica that sent the request stands still (no `alive`)
/// and the database clock jumps by a day. No core frees the job before the whole lease, which is
/// longer than the timeout, has passed since the request.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_clock_jump_frees_no_job_of_a_paused_replica(pool: sqlx::PgPool) {
    const LEASE: Duration = Duration::from_secs(3);
    let app = store::tests::pg_live(&pool).await;
    let stores: [Arc<dyn JobStore>; 2] = [
        Arc::new(store::PgJobStore::new(pool.clone())),
        Arc::new(store::PgJobStore::new(pool.clone())),
    ];
    let store = stores[0].clone();
    let sent = tokio::time::Instant::now();
    let (cores, refs) = started(stores, app, &["j"], LEASE).await;
    let key = key_of_ref(&refs[0]);
    // The clock jumps: all times of the run are a day ago.
    let mut tx = pool.begin().await.unwrap();
    let jump = "update app_jobs set started_at = started_at - interval '1 day', \
                lease_until = lease_until - interval '1 day'";
    for sql in ["set local ruum.system = 'on'", jump] {
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
    let later = crate::now() + time::Duration::minutes(5);
    let mut early = 0;
    loop {
        for core in &cores {
            core.settle(later).await.unwrap();
        }
        let checked = tokio::time::Instant::now();
        if store.run(&key, refs[0].run_id).await.unwrap().is_none() {
            break;
        }
        early += 1;
        // Its next due time waits meanwhile.
        assert_eq!(store.due(later, 5, 5, None).await.unwrap().0, vec![]);
        assert!(checked - sent < LEASE * 4, "the job stays blocked");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(sent.elapsed() >= LEASE && early > 0, "freed too early");
    assert_eq!(store.due(later, 5, 5, None).await.unwrap().0.len(), 1);
}

/// The wait is the run's own lease, and counts anew for a renewed lease that runs out again.
#[test]
fn a_renewed_lease_starts_the_wait_again() {
    const LASTS: Duration = Duration::from_millis(50);
    let store = Arc::new(store::MemoryJobStore::default());
    let jobs = AppJobs::new(store, SecretValue::new("a".repeat(MIN_TOKEN_BYTES))).unwrap();
    assert_eq!(
        jobs.longest_wait,
        CONNECT_LIMIT + MAX_TIMEOUT + LEASE_MARGIN
    );
    let key = JobKey {
        tenant: TenantId::new(),
        app: NodeId::new(),
        job: "j".into(),
    };
    let run = |lease, lasts| OpenRun {
        id: Uuid::nil(),
        slot: crate::now(),
        deployment: Uuid::nil(),
        started: true,
        expired: true,
        lease,
        lasts,
    };
    let lost = |lease, lasts| !jobs.lost(&[(key.clone(), run(lease, lasts))]).is_empty();
    assert!(!lost(1, LASTS));
    std::thread::sleep(LASTS * 2);
    assert!(!lost(2, LASTS));
    std::thread::sleep(LASTS * 2);
    assert!(!lost(2, Duration::from_secs(60)));
    assert!(lost(2, LASTS));
    // A run that is no longer in the list is forgotten.
    assert!(jobs.lost(&[]).is_empty());
    assert!(!lost(2, LASTS));
}
