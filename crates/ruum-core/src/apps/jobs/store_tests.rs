use super::*;
use crate::apps::roles::conformance::tests::{pg_app, pg_tenant};
use std::sync::Arc;
use time::macros::datetime;

const S: &str = "*/5 * * * *";
const T0: OffsetDateTime = datetime!(2026-12-22 10:00 UTC);
const FIVE: time::Duration = time::Duration::minutes(5);
const LONG: Duration = Duration::from_secs(600);
const SHORT: Duration = Duration::from_millis(50);

/// Two replicas over the same rows, and what makes a deployment the live one.
struct Pair {
    a: Arc<dyn JobStore>,
    b: Arc<dyn JobStore>,
    pool: Option<sqlx::PgPool>,
    mem: Option<Arc<MemoryJobStore>>,
}

impl Pair {
    /// Moves the open run's lease into the past so tests that already proved a live lease
    /// holds do not depend on a short wall-clock lease (backlog T-551).
    async fn expire_now(&self, key: &JobKey) {
        if let Some(pool) = &self.pool {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("set local ruum.system = 'on'")
                .execute(&mut *tx)
                .await
                .unwrap();
            let done = sqlx::query(
                "update app_jobs set lease_until = clock_timestamp() - interval '1 second' \
                 where tenant_id = $1 and app_node_id = $2 and job = $3 and run_id is not null",
            )
            .bind(key.tenant)
            .bind(key.app)
            .bind(&key.job)
            .execute(&mut *tx)
            .await
            .unwrap();
            assert_eq!(done.rows_affected(), 1, "expire_now: {key:?}");
            tx.commit().await.unwrap();
        } else if let Some(mem) = &self.mem {
            let mut rows = mem.lock();
            let run = rows
                .jobs
                .get_mut(key)
                .and_then(|j| j.run.as_mut())
                .expect("open run to expire");
            run.until = tokio::time::Instant::now();
        }
    }

    async fn system(&self, sql: &'static str, t: TenantId, id: Uuid, value: Uuid) {
        let Some(pool) = &self.pool else { return };
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let done = sqlx::query(sql)
            .bind(t)
            .bind(id)
            .bind(value)
            .execute(&mut *tx)
            .await
            .unwrap();
        assert_eq!(done.rows_affected(), 1, "{sql}");
        tx.commit().await.unwrap();
    }

    async fn go_live(&self, t: TenantId, app: NodeId, deployment: Uuid) {
        // The columns that the row needs; the fence reads only which deployment is live.
        let row = "insert into app_deployments (tenant_id, id, app_node_id, environment, state, \
                   short_id, archive_hash, archive_size, archive_chunks, created_kind, created_by) \
                   values ($1, $3, $2, 'live', 'pending', \
                           right(replace($3::uuid::text, '-', ''), 8), \
                           decode(repeat('07', 32), 'hex'), 1, '', 'user', $2)";
        self.system(row, t, app.0, deployment).await;
        let sql = "update apps set live_deployment_id = $3 where tenant_id = $1 and node_id = $2";
        self.system(sql, t, app.0, deployment).await;
    }

    /// Makes a new live deployment of the app with these jobs, all due first at `first`.
    async fn release(
        &self,
        t: TenantId,
        app: NodeId,
        jobs: &[&str],
        first: OffsetDateTime,
    ) -> Uuid {
        let deployment = Uuid::now_v7();
        self.go_live(t, app, deployment).await;
        let jobs: Vec<SyncJob> = jobs.iter().map(|j| sync_job(j, S, first)).collect();
        self.a.sync(t, app, deployment, &jobs).await.unwrap();
        deployment
    }

    /// The outcomes of the pending records, which are then written.
    async fn records(&self) -> Vec<(String, OffsetDateTime)> {
        let mut out = Vec::new();
        for p in self.b.take_records(100, 100, None).await.unwrap().0 {
            assert_eq!(p.record.run.is_none(), p.record.outcome == "skipped");
            out.push((p.record.outcome, p.record.slot));
            self.b.drop_record(p.tenant, p.id).await.unwrap();
        }
        out.sort_by_key(|r| r.1);
        out
    }
}

fn sync_job(job: &str, schedule: &str, first_due: OffsetDateTime) -> SyncJob {
    SyncJob {
        job: job.into(),
        schedule: schedule.into(),
        first_due,
    }
}

fn new_run(due: &DueJob, lease: Duration) -> NewRun {
    NewRun {
        due: due.clone(),
        slot: due.next_due,
        next: due.next_due + FIVE,
        run: Uuid::now_v7(),
        lease,
        tenant_runs: 2,
        record: None,
    }
}

fn record(job: &str, run: Option<Uuid>, slot: OffsetDateTime, outcome: &str) -> JobRecord {
    JobRecord {
        deployment: Uuid::now_v7(),
        job: job.into(),
        run,
        slot,
        outcome: outcome.into(),
        reason: Some("because".into()),
        status: Some(200),
        duration_ms: Some(7),
    }
}

/// Waits until the store itself reports `run`'s lease as expired, instead of sleeping a
/// fixed duration (backlog T-551).
async fn wait_expired(store: &dyn JobStore, key: &JobKey, run: Uuid) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if store
            .run(key, run)
            .await
            .unwrap()
            .is_some_and(|open| open.expired)
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "lease of {key:?} ({run}) did not expire in time"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn conforms(h: &Pair, t: TenantId, apps: [NodeId; 3], other: TenantId, others: NodeId) {
    let (a, b) = (&h.a, &h.b);
    assert!((a.now().await.unwrap() - crate::now()).abs() < time::Duration::minutes(5));
    let first = h.release(t, apps[0], &["nightly"], T0).await;
    let key = JobKey {
        tenant: t,
        app: apps[0],
        job: "nightly".into(),
    };
    let live = [
        (t, apps[0], first),
        (t, apps[1], Uuid::now_v7()),
        (other, apps[0], first),
    ];
    assert_eq!(b.synced(&live[..2]).await.unwrap(), HashSet::from([first]));
    assert_eq!(b.synced(&live[1..]).await.unwrap(), HashSet::new());

    // Due from its time on.
    assert_eq!(a.due(T0 - FIVE, 2, 10, None).await.unwrap().0, vec![]);
    let due = a.due(T0, 2, 10, None).await.unwrap().0;
    assert_eq!(due.len(), 1);
    assert_eq!((&due[0].key, due[0].next_due), (&key, T0));
    assert_eq!(due[0].deployment, first);

    // Many claims of one due time by two replicas: one gets it.
    let mut tasks = Vec::new();
    for i in 0..16 {
        let (s, r) = (
            if i % 2 == 0 { a.clone() } else { b.clone() },
            new_run(&due[0], LONG),
        );
        tasks.push(tokio::spawn(async move {
            s.claim(&r).await.unwrap().then_some(r.run)
        }));
    }
    let mut won = Vec::new();
    for x in tasks {
        won.extend(x.await.unwrap());
    }
    assert_eq!(won.len(), 1);
    let run = won[0];

    // Another tenant sees and changes nothing of it.
    let foreign = JobKey {
        tenant: other,
        ..key.clone()
    };
    let end = record("nightly", Some(run), T0, "succeeded");
    assert_eq!(b.run(&foreign, run).await.unwrap(), None);
    assert_eq!(
        b.mark_started(&foreign, run, LONG).await.unwrap(),
        Marked::NotClaimed
    );
    assert!(!b.finish(&foreign, run, &end).await.unwrap());

    // It starts once.
    let none = Uuid::now_v7();
    assert_eq!(
        b.mark_started(&key, none, LONG).await.unwrap(),
        Marked::NotClaimed
    );
    assert_eq!(
        b.run(&key, run).await.unwrap().unwrap().lasts,
        Duration::ZERO
    );
    assert_eq!(a.mark_started(&key, run, LONG).await.unwrap(), Marked::Yes);
    assert_eq!(b.run(&key, run).await.unwrap().unwrap().lasts, LONG);
    assert_eq!(
        b.mark_started(&key, run, LONG).await.unwrap(),
        Marked::NotClaimed
    );

    // Its lease is renewed, never shortened, and not by another tenant.
    let lease = a.run(&key, run).await.unwrap().unwrap().lease;
    assert!(!b.renew(&foreign, run, LONG * 2).await.unwrap());
    assert!(!b.renew(&key, none, LONG * 2).await.unwrap());
    assert!(b.renew(&key, run, SHORT).await.unwrap());
    let open = a.run(&key, run).await.unwrap().unwrap();
    assert!(open.lease == lease && !open.expired);
    assert!(b.renew(&key, run, LONG * 2).await.unwrap());
    assert_ne!(a.run(&key, run).await.unwrap().unwrap().lease, lease);

    // While it goes on, the next due time is skipped, once.
    let t1 = T0 + FIVE;
    assert_eq!(b.due(t1, 2, 10, None).await.unwrap().0, vec![]);
    let busy = b.due_running(t1, 10).await.unwrap();
    assert_eq!((busy.len(), busy[0].next_due), (1, t1));
    assert!(!a.claim(&new_run(&busy[0], LONG)).await.unwrap());
    let skipped = record("nightly", None, t1, "skipped");
    let t2 = t1 + FIVE;
    assert!(
        !a.advance(&busy[0], t2, false, Some(&skipped))
            .await
            .unwrap()
    );
    assert!(a.advance(&busy[0], t2, true, Some(&skipped)).await.unwrap());
    assert!(!b.advance(&busy[0], t2, true, Some(&skipped)).await.unwrap());
    assert_eq!(b.expired(10).await.unwrap(), vec![]);

    // It ends once, with its record.
    let open = b.run(&key, run).await.unwrap().unwrap();
    assert!(open.started && !open.expired && open.slot == T0 && open.deployment == first);
    assert!(!b.expire(&key, &open, t1, Some(&end)).await.unwrap());
    assert!(b.finish(&key, run, &end).await.unwrap());
    assert!(!a.finish(&key, run, &end).await.unwrap());
    let kept = a.take_records(1, 10, None).await.unwrap().0;
    assert_eq!(kept.len(), 1, "one of each tenant");
    assert_eq!((kept[0].tenant, kept[0].app), (t, apps[0]));
    a.drop_record(other, kept[0].id).await.unwrap();
    a.drop_record(t, kept[0].id).await.unwrap();
    let left = b.take_records(10, 10, None).await.unwrap().0;
    assert_eq!(left.len(), 1);
    assert_eq!(
        b.take_records(10, 10, None).await.unwrap().0,
        vec![],
        "taken: later again"
    );
    b.drop_record(t, left[0].id).await.unwrap();
    let mut both = [kept[0].record.clone(), left[0].record.clone()];
    both.sort_by_key(|r| r.slot);
    assert_eq!(both, [end, skipped]);

    // A claim runs out before the start: no start any more, and the due time is free again.
    let due = b.due(t2, 2, 10, None).await.unwrap().0.remove(0);
    assert_eq!(due.next_due, t2);
    let lapsed = new_run(&due, SHORT);
    assert!(a.claim(&lapsed).await.unwrap());
    wait_expired(b.as_ref(), &key, lapsed.run).await;
    assert_eq!(
        a.mark_started(&key, lapsed.run, LONG).await.unwrap(),
        Marked::NotClaimed
    );
    // Only the lease of a started run is renewed.
    assert!(!a.renew(&key, lapsed.run, LONG).await.unwrap());
    let gone = b.expired(10).await.unwrap();
    assert_eq!(
        (gone.len(), &gone[0].0, gone[0].1.id),
        (1, &key, lapsed.run)
    );
    // Not when a newer due time is there.
    assert!(!b.expire(&key, &gone[0].1, t2 + FIVE, None).await.unwrap());
    assert!(b.expire(&key, &gone[0].1, t2, None).await.unwrap());
    assert!(!a.expire(&key, &gone[0].1, t2, None).await.unwrap());
    let again = new_run(&a.due(t2, 2, 10, None).await.unwrap().0[0], LONG);
    assert_eq!(again.slot, t2);
    assert!(a.claim(&again).await.unwrap());

    // A started run that runs out never goes back into the queue.
    assert_eq!(
        b.mark_started(&key, again.run, SHORT).await.unwrap(),
        Marked::Yes
    );
    wait_expired(b.as_ref(), &key, again.run).await;
    let lost = b.expired(10).await.unwrap().remove(0).1;
    assert!(lost.started);
    assert!(!a.expire(&key, &lost, t2, None).await.unwrap());

    // A run that goes on renews its lease also after it ran out: it is not ended then.
    // Renew with LONG so slow Postgres never expires it before the live assertions, then
    // expire its lease explicitly to test the post-expiry cleanup below (backlog T-551).
    let r = record("nightly", Some(lost.id), t2, "lost");
    assert!(b.renew(&key, lost.id, LONG).await.unwrap());
    assert_eq!(a.expired(10).await.unwrap(), vec![]);
    assert!(!a.expire(&key, &lost, t2, Some(&r)).await.unwrap());
    h.expire_now(&key).await;
    let lost = OpenRun {
        lease: b.expired(10).await.unwrap().remove(0).1.lease,
        ..lost
    };

    // The job is gone from the live deployment: its lost run is still found and recorded.
    h.release(t, apps[0], &[], T0).await;
    assert_eq!(b.expired(10).await.unwrap().len(), 1);
    assert!(a.expire(&key, &lost, t2, Some(&r)).await.unwrap());
    assert_eq!(h.records().await, [("lost".to_owned(), t2)]);
    assert_eq!(a.due(t2 + FIVE * 10, 2, 10, None).await.unwrap().0, vec![]);

    // A release keeps the due time of an unchanged schedule, and an old one writes nothing.
    let old = h
        .release(t, apps[0], &["keeps", "changes", "goes"], T0)
        .await;
    let next = Uuid::now_v7();
    h.go_live(t, apps[0], next).await;
    let jobs = [
        sync_job("keeps", S, t2),
        sync_job("changes", "0 * * * *", t2),
        sync_job("new", S, t2),
    ];
    a.sync(t, apps[0], next, &jobs).await.unwrap();
    if h.pool.is_some() {
        a.sync(t, apps[0], old, &[]).await.unwrap();
    }
    let mut dues: Vec<_> = a
        .due(t2, 9, 10, None)
        .await
        .unwrap()
        .0
        .into_iter()
        .map(|d| (d.key.job, d.next_due, d.deployment))
        .collect();
    dues.sort();
    let want = [("changes", t2), ("keeps", T0), ("new", t2)].map(|(j, d)| (j.into(), d, next));
    assert_eq!(dues, want);
    h.release(t, apps[0], &[], T0).await;

    // Fair between tenants, and at most two runs of a tenant.
    h.release(t, apps[1], &["a", "b"], T0).await;
    h.release(t, apps[2], &["c"], T0).await;
    h.release(other, others, &["z"], T0 + FIVE).await;
    let names = |d: &[DueJob]| d.iter().map(|d| d.key.job.clone()).collect::<Vec<_>>();
    let all = a.due(t2, 2, 10, None).await.unwrap().0;
    assert_eq!(all.len(), 3);
    assert_eq!(names(&a.due(t2, 2, 2, None).await.unwrap().0)[1], "z");
    assert_eq!(a.due(t2, 9, 10, None).await.unwrap().0.len(), 4);
    let mine: Vec<DueJob> = a.due(t2, 9, 10, None).await.unwrap().0;
    let mine: Vec<&DueJob> = mine.iter().filter(|d| d.key.tenant == t).collect();
    let (one, two) = (new_run(mine[0], LONG), new_run(mine[1], LONG));
    assert!(a.claim(&one).await.unwrap() && b.claim(&two).await.unwrap());
    assert_eq!(names(&a.due(t2, 2, 10, None).await.unwrap().0), ["z"]);
    let third = new_run(mine[2], LONG);
    assert!(
        !a.claim(&third).await.unwrap(),
        "over the runs of the tenant"
    );
    h.expire_now(&two.due.key).await;
    assert!(b.claim(&third).await.unwrap(), "it waited and was not lost");
}

#[tokio::test]
async fn memory_store_conforms() {
    let mem = Arc::new(MemoryJobStore::default());
    let s: Arc<dyn JobStore> = mem.clone();
    let id = || NodeId(Uuid::now_v7());
    let h = Pair {
        a: s.clone(),
        b: s,
        pool: None,
        mem: Some(mem),
    };
    let (t, other) = (TenantId(Uuid::now_v7()), TenantId(Uuid::now_v7()));
    conforms(&h, t, [id(), id(), id()], other, id()).await;
}

fn pg(pool: &sqlx::PgPool) -> Pair {
    Pair {
        a: Arc::new(PgJobStore::new(pool.clone())),
        b: Arc::new(PgJobStore::new(pool.clone())),
        pool: Some(pool.clone()),
        mem: None,
    }
}

/// An app with a live deployment.
pub(in crate::apps::jobs) async fn pg_live(pool: &sqlx::PgPool) -> (TenantId, NodeId, Uuid) {
    let (t, u) = pg_tenant(pool).await;
    let app = pg_app(pool, t, u).await;
    let deployment = Uuid::now_v7();
    pg(pool).go_live(t, app, deployment).await;
    (t, app, deployment)
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_store_conforms(pool: sqlx::PgPool) {
    let (t, u) = pg_tenant(&pool).await;
    let (other, ou) = pg_tenant(&pool).await;
    let apps = [
        pg_app(&pool, t, u).await,
        pg_app(&pool, t, u).await,
        pg_app(&pool, t, u).await,
    ];
    let others = pg_app(&pool, other, ou).await;
    conforms(&pg(&pool), t, apps, other, others).await;
}

/// Kimi review of R-5, finding 1: the transaction that starts a run refuses a run whose
/// deployment was replaced, or whose app was suspended or put in the trash, after the claim.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_starts_only_a_run_that_still_serves(pool: sqlx::PgPool) {
    let h = pg(&pool);
    let (t, u) = pg_tenant(&pool).await;
    let suspend = "update typed_nodes set state = 'suspended' where tenant_id = $1 \
                   and node_id = $2 and $3::uuid is not null";
    let trash = "update nodes set trashed_at = now(), trash_root = id where tenant_id = $1 \
                 and id = $2 and $3::uuid is not null";
    let replace = "";
    for (change, want) in [
        (None, Marked::Yes),
        (Some(replace), Marked::Gone),
        (Some(suspend), Marked::Gone),
        (Some(trash), Marked::Gone),
    ] {
        let app = pg_app(&pool, t, u).await;
        h.release(t, app, &["j"], T0).await;
        let due = h.a.due(T0, 9, 10, None).await.unwrap().0;
        let due = due.iter().find(|d| d.key.app == app).unwrap();
        let run = NewRun {
            tenant_runs: 9,
            ..new_run(due, LONG)
        };
        assert!(h.a.claim(&run).await.unwrap());
        match change {
            Some("") => h.go_live(t, app, Uuid::now_v7()).await,
            Some(sql) => h.system(sql, t, app.0, Uuid::now_v7()).await,
            None => {}
        }
        let got = h.b.mark_started(&due.key, run.run, LONG).await.unwrap();
        assert_eq!(got, want, "{change:?}");
    }
}

/// Kimi review of R-5, finding 6: the longest schedule that a manifest may have fits its row.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_takes_the_longest_schedule(pool: sqlx::PgPool) {
    let h = pg(&pool);
    let (t, u) = pg_tenant(&pool).await;
    let app = pg_app(&pool, t, u).await;
    let deployment = Uuid::now_v7();
    h.go_live(t, app, deployment).await;
    let max = crate::apps::jobs::MAX_SCHEDULE_CHARS;
    let mut schedule = "0 3 * * 1".to_owned();
    while schedule.len() + 2 <= max {
        schedule.push_str(",1");
    }
    schedule = format!("{schedule:0<max$}").replace(",10", ",1");
    schedule.truncate(max);
    let jobs = [sync_job("j", &schedule, T0)];
    h.a.sync(t, app, deployment, &jobs).await.unwrap();
    assert_eq!(
        h.a.due(T0, 9, 10, None).await.unwrap().0[0].schedule,
        schedule
    );
}

/// A plan by the index `index` in which no step reads more than a few rows.
fn small(plan: &str, index: &str) {
    assert!(plan.contains(index), "{plan}");
    assert!(!plan.contains("Seq Scan"), "{plan}");
    // `rows` is the average of one loop, so the work of a step is rows times loops.
    let number = |step: &str, key: &str| {
        let v = step.split(key).nth(1).unwrap();
        let end = v.find([' ', ')']).unwrap();
        v[..end].parse::<f64>().unwrap()
    };
    for step in plan.split("(actual ").skip(1) {
        let work = number(step, "rows=") * number(step, "loops=");
        assert!(work < 50.0, "{plan}");
    }
}

/// Kimi reviews of R-5: what a round costs does not grow with the queue, due or not, nor with the
/// records that wait: both are walked by their index.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_reads_the_queue_by_its_index(pool: sqlx::PgPool) {
    let (t, u) = pg_tenant(&pool).await;
    let app = pg_app(&pool, t, u).await;
    let mut tx = pool.begin().await.unwrap();
    for sql in [
        "set local ruum.system = 'on'",
        "insert into app_jobs (tenant_id, app_node_id, job, deployment_id, schedule, next_due) \
         select a.tenant_id, a.node_id, 'j' || i, a.node_id, '0 3 * * *', \
                '2030-01-01'::timestamptz + make_interval(mins => i) \
         from apps a, generate_series(1, 20000) i",
        "analyze app_jobs",
    ] {
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
    }
    // Not due, then all due: the walk reads a few rows of the tenant either way.
    for now in [T0, datetime!(2040-01-01 0:00 UTC)] {
        let plan: Vec<String> =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("explain (analyze) {DUE_SQL}")))
                .bind(now)
                .bind(5i64)
                .bind(None::<Uuid>)
                .bind(500i32)
                .fetch_all(&mut *tx)
                .await
                .unwrap();
        small(&plan.join("\n"), "app_jobs_due_idx");
    }
    // A large backlog of records too.
    for sql in [
        "insert into app_job_records (tenant_id, id, app_node_id, deployment_id, job, due, \
                outcome) \
         select a.tenant_id, gen_random_uuid(), a.node_id, a.node_id, 'j', now(), 'missed' \
         from apps a, generate_series(1, 20000) i",
        "analyze app_job_records",
    ] {
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
    }
    let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "explain (analyze) {RECORDS_SQL}"
    )))
    .bind(5i64)
    .bind(None::<Uuid>)
    .bind(500i32)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    small(&plan.join("\n"), "app_job_records_next_idx");
    let _ = app;
}

/// Kimi re-check of R-5, finding 1: many tenants are walked in rounds, and none is left out.
#[tokio::test]
async fn every_tenant_gets_its_turn() {
    let s = MemoryJobStore::default();
    let mut want = Vec::new();
    for _ in 0..10 {
        let (t, app) = (TenantId(Uuid::now_v7()), NodeId(Uuid::now_v7()));
        let jobs = ["a", "b", "c"].map(|j| sync_job(j, S, T0));
        s.sync(t, app, Uuid::now_v7(), &jobs).await.unwrap();
        want.push(t);
    }
    let mut got = Vec::new();
    let mut after = None;
    for _ in 0..4 {
        let (due, next) = s.due(T0, 5, 3, after).await.unwrap();
        got.extend(due.into_iter().map(|d| d.key.tenant));
        after = next;
    }
    // 3 + 3 + 3 tenants, then the last one with its three jobs, and from the start again.
    want.extend([want[9]; 2]);
    assert_eq!(got, want);
    assert_eq!(after, None);
}

/// Kimi re-check of R-5, finding 3: the changes that keep a record wait for the purge of the app at
/// the app's row, before they lock the job's row, so the two never wait for each other.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_purge_and_the_end_of_a_run_do_not_deadlock(pool: sqlx::PgPool) {
    let h = pg(&pool);
    let (t, u) = pg_tenant(&pool).await;
    for change in ["finish", "expire", "advance", "claim"] {
        let app = pg_app(&pool, t, u).await;
        h.release(t, app, &["j"], T0).await;
        let due = h.a.due(T0, 9, 10, None).await.unwrap().0;
        let due = due.into_iter().find(|d| d.key.app == app).unwrap();
        let mut run = new_run(&due, SHORT);
        (run.tenant_runs, run.record) = (99, Some(record("j", None, T0, "missed")));
        if change == "finish" || change == "expire" {
            assert!(h.a.claim(&run).await.unwrap());
            wait_expired(h.a.as_ref(), &due.key, run.run).await;
        }
        let open = h.a.run(&due.key, run.run).await.unwrap();

        // The purge holds the app's row.
        let mut purge = pool.begin().await.unwrap();
        for sql in [
            "set local ruum.system = 'on'",
            "set local lock_timeout = '300ms'",
        ] {
            sqlx::query(sql).execute(&mut *purge).await.unwrap();
        }
        let lock = "select 1 from apps where tenant_id = $1 and node_id = $2 for update";
        sqlx::query(lock)
            .bind(t)
            .bind(app)
            .execute(&mut *purge)
            .await
            .unwrap();
        let s = h.b.clone();
        let task = tokio::spawn(async move {
            let r = record("j", Some(run.run), T0, "lost");
            match change {
                "finish" => s.finish(&due.key, run.run, &r).await,
                "expire" => s.expire(&due.key, &open.unwrap(), T0, Some(&r)).await,
                "advance" => s.advance(&due, T0 + FIVE, false, Some(&r)).await,
                _ => s.claim(&run).await,
            }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!task.is_finished(), "{change} waits for the app's row");
        // The purge gets the job's row at once.
        let delete = "delete from app_jobs where tenant_id = $1 and app_node_id = $2";
        let done = sqlx::query(delete)
            .bind(t)
            .bind(app)
            .execute(&mut *purge)
            .await;
        assert_eq!(done.unwrap().rows_affected(), 1, "{change}");
        purge.commit().await.unwrap();
        assert!(!task.await.unwrap().unwrap(), "{change}: the job is gone");
    }
}

/// Kimi review 3 of R-5, finding 2: the walks of the queue and of the records over more tenants
/// than one read visits reach every tenant once, also when the limit cuts them.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_walks_reach_every_tenant(pool: sqlx::PgPool) {
    let mut tx = pool.begin().await.unwrap();
    for sql in [
        "set local ruum.system = 'on'",
        // Rows of many tenants without their apps.
        "alter table app_jobs drop constraint app_jobs_tenant_id_fkey, \
             drop constraint app_jobs_tenant_id_app_node_id_fkey",
        "alter table app_job_records drop constraint app_job_records_tenant_id_fkey, \
             drop constraint app_job_records_tenant_id_app_node_id_fkey",
        // Every third tenant has nothing due and no record to write yet.
        "insert into app_jobs (tenant_id, app_node_id, job, deployment_id, schedule, next_due) \
         select gen_random_uuid(), gen_random_uuid(), 'j' || i, gen_random_uuid(), '0 3 * * *', \
                case when i % 3 = 0 then '2040-01-01'::timestamptz else '2026-01-01' end \
         from generate_series(1, 1201) i",
        "insert into app_job_records (tenant_id, id, app_node_id, deployment_id, job, due, \
                outcome, next_try) \
         select tenant_id, gen_random_uuid(), app_node_id, deployment_id, job, next_due, 'missed', \
                next_due from app_jobs",
    ] {
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
    let s = PgJobStore::new(pool);
    let want = 1201 - 400;
    for (limit, rounds) in [(10_000, 3), (64, 14)] {
        let (mut seen, mut after, mut n) = (Vec::new(), None, 0);
        loop {
            let (due, next) = s.due(T0, 5, limit, after).await.unwrap();
            assert!(due.len() <= limit as usize);
            seen.extend(due.into_iter().map(|d| d.key.tenant));
            (after, n) = (next, n + 1);
            if after.is_none() {
                break;
            }
        }
        assert!(n <= rounds, "{n} rounds with the limit {limit}");
        assert_eq!(seen.len(), want);
        assert_eq!(seen.into_iter().collect::<HashSet<_>>().len(), want);
    }
    let (mut seen, mut after) = (HashSet::new(), None);
    loop {
        let (records, next) = s.take_records(4, 64, after).await.unwrap();
        for r in records {
            assert!(seen.insert(r.tenant), "a record came twice");
        }
        after = next;
        if after.is_none() {
            break;
        }
    }
    assert_eq!(seen.len(), want);
}
