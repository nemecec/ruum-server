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
    use crate::apps::deployments::fail_closed;
    let m = manifest(json!({ "a": { "schedule": "0 3 * * *", "path": "/a" } }));
    assert!(fail_closed(&m, true, true, false).is_err());
    assert!(fail_closed(&m, true, true, true).is_ok());
    // An app without jobs needs none.
    assert!(fail_closed(&manifest(json!({})), true, true, false).is_ok());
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

/// Kimi's independent review of R-5, finding 2: a run whose lease ran out while it goes on (the
/// database clock jumped) is not lost while its scheduler renews the lease. Without the scheduler
/// it is lost after the grace, once.
#[tokio::test]
async fn a_run_that_goes_on_is_not_lost() {
    const GRACE: Duration = Duration::from_millis(400);
    let mut s = Services::in_memory();
    let store = Arc::new(store::MemoryJobStore::default());
    let token = SecretValue::new("a".repeat(MIN_TOKEN_BYTES));
    let mut jobs = AppJobs::new(store.clone(), token).unwrap();
    assert_eq!(jobs.lost_grace, LOST_GRACE);
    jobs.lost_grace = GRACE;
    s.set_app_jobs(jobs);
    let svc = JobService::new(&s);
    let (tenant, app, slot) = (TenantId::new(), NodeId::new(), crate::now());
    let jobs = ["runs", "dead"].map(|job| SyncJob {
        job: job.into(),
        schedule: "*/5 * * * *".into(),
        first_due: slot,
    });
    store
        .sync(tenant, app, Uuid::now_v7(), &jobs)
        .await
        .unwrap();
    let short = Duration::from_millis(1);
    let mut refs = Vec::new();
    for due in store.due(slot, 2, 2, None).await.unwrap().0 {
        let run = NewRun {
            slot,
            next: slot + time::Duration::minutes(5),
            run: Uuid::now_v7(),
            lease: CLAIM_LEASE,
            tenant_runs: 2,
            record: None,
            due,
        };
        assert!(store.claim(&run).await.unwrap());
        let key = &run.due.key;
        let started = store.mark_started(key, run.run, short).await.unwrap();
        assert_eq!(started, Marked::Yes);
        refs.push(RunRef {
            tenant_id: tenant,
            app_id: app,
            job: key.job.clone(),
            run_id: run.run,
        });
    }
    refs.sort_by(|a, b| b.job.cmp(&a.job));
    let [runs, dead] = &refs[..] else { panic!() };
    tokio::time::sleep(short * 5).await;
    svc.settle(slot).await.unwrap();
    tokio::time::sleep(GRACE / 2).await;
    svc.settle(slot).await.unwrap();
    // Neither is ended within the grace.
    assert!(
        store
            .run(&key_of_ref(dead), dead.run_id)
            .await
            .unwrap()
            .is_some()
    );
    assert!(svc.alive(runs).await.unwrap());
    tokio::time::sleep(GRACE).await;
    svc.settle(slot).await.unwrap();
    assert!(svc.alive(runs).await.unwrap());
    assert!(!svc.alive(dead).await.unwrap());
    svc.settle(slot).await.unwrap();
    let records = store.take_records(10, 10, None).await.unwrap().0;
    let got: Vec<_> = records
        .iter()
        .map(|r| (r.record.run, r.record.outcome.as_str()))
        .collect();
    assert_eq!(got, [(Some(dead.run_id), "lost")]);
}

/// The grace counts anew for a renewed lease that runs out again.
#[test]
fn a_renewed_lease_starts_the_grace_again() {
    let store = Arc::new(store::MemoryJobStore::default());
    let mut jobs = AppJobs::new(store, SecretValue::new("a".repeat(MIN_TOKEN_BYTES))).unwrap();
    jobs.lost_grace = Duration::from_millis(50);
    let key = JobKey {
        tenant: TenantId::new(),
        app: NodeId::new(),
        job: "j".into(),
    };
    let run = |lease| OpenRun {
        id: Uuid::nil(),
        slot: crate::now(),
        deployment: Uuid::nil(),
        started: true,
        expired: true,
        lease,
    };
    let lost = |lease| !jobs.lost(&[(key.clone(), run(lease))]).is_empty();
    assert!(!lost(1));
    std::thread::sleep(jobs.lost_grace * 2);
    assert!(!lost(2));
    std::thread::sleep(jobs.lost_grace * 2);
    assert!(lost(2));
    // A run that is no longer in the list is forgotten.
    assert!(jobs.lost(&[]).is_empty());
    assert!(!lost(2));
}
