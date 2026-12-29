//! The stored usage: one conformance suite for the memory and the Postgres store, the buffered
//! sink over both, and the Postgres-only parts (row-level security, the roll-up).

use super::buffer::BufferedSink;
use super::memory::MemoryUsageStore;
use super::postgres::PgUsageStore;
use super::quota::Room;
use super::requests::{SlotCounts, SlotHour};
use super::runtime::{RunSoFar, RunUse};
use super::store::{
    BATCH_LIFE, BATCH_MEMORY, Batch, Counter, Payer, SLOT_MEMORY, SNAPSHOT_LEASE, StorageClaim,
    Suspension, Totals, UsageStore,
};
use super::*;
use crate::actor::PrincipalRef;
use crate::ids::{PrincipalId, UserId};
use sqlx::PgPool;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use time::macros::{date, datetime};

const HOUR: OffsetDateTime = datetime!(2026-12-10 09:00 UTC);
const MONTH: OffsetDateTime = datetime!(2026-12-01 00:00 UTC);
const NEXT: OffsetDateTime = datetime!(2027-01-01 00:00 UTC);

fn event(tenant: TenantId, app: NodeId, charged: Charged, meter: Meter, q: i64) -> UsageEvent {
    UsageEvent {
        tenant,
        app,
        deployment: None,
        charged,
        meter,
        quantity: q,
        at: HOUR + time::Duration::minutes(12),
    }
}

fn agent(user: UserId) -> Actor {
    Actor {
        actor: PrincipalRef {
            kind: PrincipalKind::Agent,
            id: PrincipalId(Uuid::now_v7()),
        },
        on_behalf_of: Some(user),
    }
}

fn batch(tenant: TenantId, app: NodeId, q: i64) -> Batch {
    let c = Counter {
        hour: HOUR,
        app,
        meter: Meter::TelemetryBytes,
        payer: Payer::App,
    };
    Batch {
        id: Uuid::now_v7(),
        tenant,
        made_at: HOUR,
        counters: [(c, q)].into(),
        events: Vec::new(),
    }
}

async fn bytes(store: &dyn UsageStore, tenant: TenantId) -> i64 {
    let t = store.totals(tenant, MONTH, NEXT).await.unwrap();
    t.get(Meter::TelemetryBytes)
}

/// The claim of a day that nobody holds.
async fn claimed(s: &dyn UsageStore, t: TenantId, day: time::Date, now: OffsetDateTime) -> Uuid {
    match s.claim_storage_day(t, day, now).await.unwrap() {
        StorageClaim::Mine(c) => c,
        other => panic!("no claim: {other:?}"),
    }
}

/// A store with faults: it loses the answers of the first `lose` writes after the inner store
/// took them, refuses the sums of every space while `no_sums` is set, and refuses the next
/// `no_marks` reads of the suspensions.
pub(super) struct Faulty {
    pub inner: Arc<dyn UsageStore>,
    pub lose: AtomicU32,
    pub no_sums: AtomicBool,
    pub no_marks: AtomicU32,
}

impl Faulty {
    pub fn new(inner: Arc<dyn UsageStore>, lose: u32) -> Arc<Self> {
        Arc::new(Self {
            inner,
            lose: AtomicU32::new(lose),
            no_sums: AtomicBool::new(false),
            no_marks: AtomicU32::new(0),
        })
    }

    fn fault(left: &AtomicU32) -> Result<()> {
        let less = |n: u32| n.checked_sub(1);
        match left.try_update(Ordering::SeqCst, Ordering::SeqCst, less) {
            Ok(_) => Err(Error::Internal("a fault of the test".into())),
            Err(_) => Ok(()),
        }
    }

    fn lost(&self) -> Result<()> {
        Self::fault(&self.lose)
    }
}

#[async_trait]
impl UsageStore for Faulty {
    async fn apply(&self, batch: &Batch) -> Result<bool> {
        let r = self.inner.apply(batch).await?;
        self.lost().map(|()| r)
    }
    async fn totals(&self, t: TenantId, a: OffsetDateTime, b: OffsetDateTime) -> Result<Totals> {
        self.inner.totals(t, a, b).await
    }
    async fn counters(
        &self,
        t: TenantId,
        a: OffsetDateTime,
        b: OffsetDateTime,
    ) -> Result<Vec<(Counter, i64)>> {
        self.inner.counters(t, a, b).await
    }
    async fn events(&self, t: TenantId, a: NodeId, n: u32) -> Result<Vec<store::EventRow>> {
        self.inner.events(t, a, n).await
    }
    async fn all_totals(
        &self,
        a: OffsetDateTime,
        b: OffsetDateTime,
    ) -> Result<BTreeMap<TenantId, Totals>> {
        if self.no_sums.load(Ordering::SeqCst) {
            return Err(Error::Internal("no sums".into()));
        }
        self.inner.all_totals(a, b).await
    }
    async fn add_slots(&self, t: TenantId, slots: &SlotCounts) -> Result<()> {
        self.inner.add_slots(t, slots).await?;
        self.lost()
    }
    async fn add_runs(&self, t: TenantId, runs: &[RunUse]) -> Result<()> {
        self.inner.add_runs(t, runs).await?;
        self.lost()
    }
    async fn claim_storage_day(
        &self,
        t: TenantId,
        d: time::Date,
        now: OffsetDateTime,
    ) -> Result<StorageClaim> {
        self.inner.claim_storage_day(t, d, now).await
    }
    async fn put_storage_day(
        &self,
        t: TenantId,
        d: time::Date,
        claim: Uuid,
        b: i64,
    ) -> Result<bool> {
        self.inner.put_storage_day(t, d, claim, b).await
    }
    async fn storage_bytes(&self, t: TenantId) -> Result<Option<i64>> {
        self.inner.storage_bytes(t).await
    }
    async fn lock_space(&self, t: TenantId) -> Result<store::SpaceLock> {
        self.inner.lock_space(t).await
    }
    async fn suspensions(&self) -> Result<Vec<Suspension>> {
        Self::fault(&self.no_marks)?;
        self.inner.suspensions().await
    }
    async fn add_suspension(&self, s: Suspension) -> Result<()> {
        self.inner.add_suspension(s).await
    }
    async fn remove_suspension(&self, s: Suspension) -> Result<()> {
        self.inner.remove_suspension(s).await
    }
    async fn prune(&self, now: OffsetDateTime) -> Result<u64> {
        self.inner.prune(now).await
    }
}

/// Many records make one counter per app, meter, payer and hour; the costly actions are stored
/// one by one too.
async fn aggregates(store: Arc<dyn UsageStore>) {
    let sink = BufferedSink::new(store.clone());
    let (t, app, user) = (TenantId::new(), NodeId::new(), UserId::new());
    let by_user = Charged::deployer(Actor::user(user)).unwrap();
    let by_agent = Charged::deployer(agent(user)).unwrap();
    for _ in 0..500 {
        let e = event(t, app, Charged::App, Meter::TelemetryBytes, 2);
        sink.record(e).await.unwrap();
    }
    for charged in [by_user, by_agent, by_agent] {
        let e = event(t, app, charged, Meter::BuildSeconds, 30);
        sink.record(e).await.unwrap();
    }
    // Another hour, and another month.
    let mut later = event(t, app, Charged::App, Meter::TelemetryBytes, 5);
    later.at += time::Duration::hours(1);
    sink.record(later.clone()).await.unwrap();
    later.at = NEXT;
    sink.record(later).await.unwrap();
    assert_eq!(sink.flush().await.stored, 1, "one write for the tenant");
    assert_eq!(sink.flush().await, Default::default(), "nothing is left");

    let rows = store.counters(t, MONTH, NEXT).await.unwrap();
    let payer = |c| Payer::of(c).unwrap();
    let row = |hour, meter, p, q| {
        let c = Counter {
            hour,
            app,
            meter,
            payer: p,
        };
        (c, q)
    };
    let mut want = vec![
        row(HOUR, Meter::BuildSeconds, payer(by_user), 30),
        row(HOUR, Meter::BuildSeconds, payer(by_agent), 60),
        row(HOUR, Meter::TelemetryBytes, Payer::App, 1000),
        row(
            HOUR + time::Duration::hours(1),
            Meter::TelemetryBytes,
            Payer::App,
            5,
        ),
    ];
    want.sort();
    assert_eq!(rows, want);
    let sums = store.totals(t, MONTH, NEXT).await.unwrap();
    assert_eq!(sums.get(Meter::BuildSeconds), 90);
    assert_eq!(sums.get(Meter::TelemetryBytes), 1005);
    let events = store.events(t, app, 10).await.unwrap();
    assert_eq!(events.len(), 3, "each build, and no telemetry batch");
    assert!(events.iter().all(|e| e.meter == Meter::BuildSeconds));

    // The next flush adds to the same rows.
    let e = event(t, app, Charged::App, Meter::TelemetryBytes, 1);
    sink.record(e).await.unwrap();
    sink.flush().await;
    assert_eq!(bytes(&*store, t).await, 1006);
    assert_eq!(store.counters(t, MONTH, NEXT).await.unwrap().len(), 4);
    // A sum never overflows.
    store.apply(&batch(t, app, i64::MAX)).await.unwrap();
    assert_eq!(bytes(&*store, t).await, i64::MAX);
}

/// A batch whose answer was lost goes out again and counts once.
async fn delivers_again(store: Arc<dyn UsageStore>) {
    let (t, app) = (TenantId::new(), NodeId::new());
    let b = batch(t, app, 7);
    assert!(store.apply(&b).await.unwrap());
    assert!(!store.apply(&b).await.unwrap());
    assert_eq!(bytes(&*store, t).await, 7);

    let sink = BufferedSink::new(Faulty::new(store.clone(), 2));
    let tele = event(t, app, Charged::App, Meter::TelemetryBytes, 10);
    let cert = event(t, app, Charged::App, Meter::DomainCertificates, 1);
    sink.record(tele.clone()).await.unwrap();
    sink.record(cert).await.unwrap();
    assert_eq!(sink.flush().await.waiting, 1);
    // What comes in the meantime is a batch of its own.
    sink.record(tele).await.unwrap();
    assert_eq!(sink.flush().await.waiting, 1);
    assert_eq!(sink.flush().await.waiting, 0);
    assert_eq!(bytes(&*store, t).await, 27);
    let sums = store.totals(t, MONTH, NEXT).await.unwrap();
    assert_eq!(sums.get(Meter::DomainCertificates), 1);
    assert_eq!(store.events(t, app, 10).await.unwrap().len(), 1);
}

/// A batch whose answer is lost for days is given up before the store forgets it, so it never
/// counts twice; the sink goes on.
async fn gives_up_old_batches(store: Arc<dyn UsageStore>) {
    assert!(BATCH_LIFE < BATCH_MEMORY);
    let (t, app) = (TenantId::new(), NodeId::new());
    let sink = BufferedSink::new(Faulty::new(store.clone(), 2));
    let tele = event(t, app, Charged::App, Meter::TelemetryBytes, 10);
    let cert = event(t, app, Charged::App, Meter::DomainCertificates, 1);
    sink.record(tele.clone()).await.unwrap();
    sink.record(cert).await.unwrap();
    let now = crate::now();
    assert_eq!(sink.flush_at(now).await.waiting, 1);
    let still = now + BATCH_LIFE - time::Duration::hours(1);
    store.prune(still).await.unwrap();
    assert_eq!(sink.flush_at(still).await.waiting, 1, "sent again");
    // The store forgot the batch; the sink does not send it any more.
    let late = now + BATCH_MEMORY + time::Duration::hours(1);
    assert_eq!(store.prune(late).await.unwrap(), 1);
    sink.record(tele).await.unwrap();
    let done = sink.flush_at(late).await;
    assert_eq!((done.stored, done.waiting), (1, 0));
    assert_eq!(bytes(&*store, t).await, 20);
}

/// The reports of a gateway slot are cumulative: any order, any repetition and any number of
/// replicas count each request once, in the hour of the report that brought it.
async fn counts_requests_once(store: Arc<dyn UsageStore>) {
    let (t, other, app) = (TenantId::new(), TenantId::new(), NodeId::new());
    let (deployment, gateways) = (Uuid::now_v7(), [Uuid::now_v7(), Uuid::now_v7()]);
    let next_hour = HOUR + time::Duration::hours(1);
    let slot = |gateway: usize, minute: i64, hour, n| {
        let k = SlotHour {
            deployment,
            gateway: gateways[gateway],
            slot_at: HOUR + time::Duration::minutes(minute),
            app,
            hour,
        };
        SlotCounts::from([(k, n)])
    };
    let requests =
        |tenant| {
            let store = store.clone();
            async move {
                let rows = store.counters(tenant, MONTH, NEXT).await.unwrap();
                assert!(rows.iter().all(|(c, _)| c.meter == Meter::Requests
                    && c.payer == Payer::App
                    && c.app == app));
                rows.iter().map(|(c, q)| (c.hour, *q)).collect::<Vec<_>>()
            }
        };
    let mut both = slot(0, 5, HOUR, 10);
    both.extend(slot(1, 5, HOUR, 20));
    let (x, y) = tokio::join!(store.add_slots(t, &both), store.add_slots(t, &both));
    x.unwrap();
    y.unwrap();
    assert_eq!(requests(t).await, [(HOUR, 30)]);
    // An older report changes nothing; a newer one adds what is new.
    store.add_slots(t, &slot(0, 5, HOUR, 4)).await.unwrap();
    store.add_slots(t, &slot(0, 5, HOUR, 13)).await.unwrap();
    assert_eq!(requests(t).await, [(HOUR, 33)]);
    // A slot that crosses the hour: each part counts in its own hour.
    let mut crossing = slot(0, 50, HOUR, 6);
    crossing.extend(slot(0, 50, next_hour, 9));
    store.add_slots(t, &crossing).await.unwrap();
    store.add_slots(t, &crossing).await.unwrap();
    assert_eq!(requests(t).await, [(HOUR, 39), (next_hour, 3)]);
    // The later hour comes first (its replica was faster): the late report of the earlier hour
    // takes its part back, also when it comes twice.
    for (hour, n) in [(next_hour, 20), (HOUR, 10), (HOUR, 10), (next_hour, 20)] {
        store.add_slots(t, &slot(1, 58, hour, n)).await.unwrap();
    }
    assert_eq!(requests(t).await, [(HOUR, 49), (next_hour, 13)]);
    // Another tenant with the same IDs has counts of its own.
    store.add_slots(other, &both).await.unwrap();
    assert_eq!(requests(other).await, [(HOUR, 30)]);
    assert_eq!(requests(t).await, [(HOUR, 49), (next_hour, 13)]);
    // An old slot that is forgotten does not disturb the growth of another.
    let later = HOUR + time::Duration::minutes(10) + SLOT_MEMORY;
    assert_eq!(store.prune(later).await.unwrap(), 4);
    let mut more = slot(0, 50, next_hour, 12);
    more.extend(slot(1, 55, next_hour, 1));
    store.add_slots(t, &more).await.unwrap();
    assert_eq!(requests(t).await, [(HOUR, 49), (next_hour, 17)]);
}

/// Several server processes add to the same counters at the same time.
async fn replicas_add_up(store: Arc<dyn UsageStore>) {
    let (t, apps) = (TenantId::new(), [NodeId::new(), NodeId::new()]);
    let run = |store: Arc<dyn UsageStore>| async move {
        let sink = BufferedSink::new(store);
        for _ in 0..20 {
            for app in apps {
                let e = event(t, app, Charged::App, Meter::TelemetryBytes, 1);
                sink.record(e).await.unwrap();
            }
            sink.flush().await;
        }
        while sink.flush().await.waiting > 0 {}
    };
    tokio::join!(
        run(store.clone()),
        run(store.clone()),
        run(store.clone()),
        run(store.clone())
    );
    assert_eq!(bytes(&*store, t).await, 160);
}

/// A tenant sees and changes only its own usage, also with the app ID or the batch ID of
/// another tenant.
async fn tenants_are_apart(store: Arc<dyn UsageStore>) {
    let (a, b, app) = (TenantId::new(), TenantId::new(), NodeId::new());
    let of_a = batch(a, app, 5);
    let mut of_b = batch(b, app, 9);
    of_b.id = of_a.id;
    assert!(store.apply(&of_a).await.unwrap());
    assert!(store.apply(&of_b).await.unwrap(), "b's own batch");
    assert_eq!((bytes(&*store, a).await, bytes(&*store, b).await), (5, 9));
    assert_eq!(store.counters(a, MONTH, NEXT).await.unwrap().len(), 1);
    let sink = BufferedSink::new(store.clone());
    let cert = event(a, app, Charged::App, Meter::DomainCertificates, 1);
    sink.record(cert).await.unwrap();
    sink.flush().await;
    assert!(store.events(b, app, 10).await.unwrap().is_empty());
    let all = store.all_totals(MONTH, NEXT).await.unwrap();
    assert_eq!(all[&a].get(Meter::TelemetryBytes), 5);
    assert_eq!(all[&b].get(Meter::TelemetryBytes), 9);

    let (day, now) = (date!(2026 - 12 - 10), HOUR);
    let claim = claimed(&*store, a, day, now).await;
    assert!(!store.put_storage_day(b, day, claim, 9).await.unwrap());
    assert!(store.put_storage_day(a, day, claim, 50).await.unwrap());
    assert_eq!(store.storage_bytes(b).await.unwrap(), None);
    let of = |tenant| Suspension { tenant, app };
    store.add_suspension(of(a)).await.unwrap();
    store.remove_suspension(of(b)).await.unwrap();
    assert_eq!(store.suspensions().await.unwrap(), [of(a)]);
}

/// One process takes a day's snapshot; a claim that was not finished runs out.
async fn storage_days(store: Arc<dyn UsageStore>) {
    let (t, day) = (TenantId::new(), date!(2026 - 12 - 10));
    let (one, two) = tokio::join!(
        store.claim_storage_day(t, day, HOUR),
        store.claim_storage_day(t, day, HOUR)
    );
    let stale = match (one.unwrap(), two.unwrap()) {
        (StorageClaim::Mine(c), StorageClaim::Held) => c,
        (StorageClaim::Held, StorageClaim::Mine(c)) => c,
        other => panic!("one claim: {other:?}"),
    };
    assert_eq!(store.storage_bytes(t).await.unwrap(), None);
    let late = HOUR + SNAPSHOT_LEASE;
    let claim = claimed(&*store, t, day, late).await;
    // The process that lost its claim comes back, before and after the other one is done.
    let put = |claim, bytes| store.put_storage_day(t, day, claim, bytes);
    assert!(!put(stale, 7).await.unwrap());
    assert!(put(claim, 50).await.unwrap());
    assert!(!put(stale, 7).await.unwrap());
    assert!(!put(claim, 8).await.unwrap(), "a finished day stands");
    let later = late + SNAPSHOT_LEASE;
    let done = store.claim_storage_day(t, day, later).await.unwrap();
    assert_eq!(done, StorageClaim::Done);
    // The newest finished snapshot counts while the next one is measured.
    let next = date!(2026 - 12 - 11);
    let claim = claimed(&*store, t, next, later).await;
    assert_eq!(store.storage_bytes(t).await.unwrap(), Some(50));
    let done = store.put_storage_day(t, next, claim, 20).await;
    assert!(done.unwrap());
    assert_eq!(store.storage_bytes(t).await.unwrap(), Some(20));
}

/// The records of a run are cumulative: a run counts while it goes on, each second once and in
/// its own hour, whatever the order of the records and the replicas that send them.
async fn counts_runs_once(store: Arc<dyn UsageStore>) {
    let (t, other, app) = (TenantId::new(), TenantId::new(), NodeId::new());
    let started = NEXT - time::Duration::minutes(10);
    let instance = crate::runtime::InstanceId::new();
    let run = |seconds| RunUse {
        instance,
        started,
        app,
        payer: Payer::App,
        live: true,
        so_far: RunSoFar {
            seconds,
            until: started + time::Duration::seconds(seconds),
            memory_mb: 64,
        },
    };
    let sums = |tenant| {
        let store = store.clone();
        async move {
            let after = NEXT + time::Duration::days(1);
            let old = store.totals(tenant, MONTH, NEXT).await.unwrap();
            let new = store.totals(tenant, NEXT, after).await.unwrap();
            assert_eq!(
                old.get(Meter::MemoryMbSeconds),
                64 * old.get(Meter::InstanceSeconds)
            );
            [old, new].map(|t| t.get(Meter::InstanceSeconds))
        }
    };
    store.add_runs(t, &[run(300)]).await.unwrap();
    assert_eq!(sums(t).await, [300, 0], "the run still goes on");
    // Another replica saw it later, over the end of the month; then an old record comes.
    let (two, late) = ([run(700)], [run(500)]);
    let (x, y) = tokio::join!(store.add_runs(t, &two), store.add_runs(t, &two));
    x.unwrap();
    y.unwrap();
    store.add_runs(t, &late).await.unwrap();
    assert_eq!(sums(t).await, [600, 100]);
    // A new run of the same instance, and the same IDs in another tenant.
    let mut again = run(5);
    again.started = NEXT + time::Duration::minutes(20);
    again.so_far.until = again.started + time::Duration::seconds(5);
    store.add_runs(t, &[again]).await.unwrap();
    store.add_runs(other, &[run(10)]).await.unwrap();
    assert_eq!(sums(t).await, [600, 105]);
    assert_eq!(sums(other).await, [10, 0]);
}

async fn suspensions_and_locks(store: Arc<dyn UsageStore>) {
    let tenant = TenantId::new();
    let s = Suspension {
        tenant,
        app: NodeId::new(),
    };
    store.add_suspension(s).await.unwrap();
    store.add_suspension(s).await.unwrap();
    assert_eq!(store.suspensions().await.unwrap(), [s]);
    store.remove_suspension(s).await.unwrap();
    assert!(store.suspensions().await.unwrap().is_empty());

    let lock = store.lock_space(tenant).await.unwrap();
    let wait = std::time::Duration::from_millis(200);
    let second = tokio::time::timeout(wait, store.lock_space(tenant)).await;
    assert!(second.is_err(), "one holder at a time");
    drop(lock);
    store.lock_space(tenant).await.unwrap();
}

/// Backlog T-588: when a space's buffer is full, `hold` still accepts counters that wait in its
/// open batch (while refusing new counters and per-event actions), without blocking other spaces
/// or exceeding the room across a flush.
async fn full_buffer_holds_open_counters(store: Arc<dyn UsageStore>) {
    let room = Room {
        all: 3,
        shared: 2,
        tenant: 2,
        reserved: 1,
    };
    let sink = BufferedSink::with_room(store.clone(), room);
    let (a, b) = (TenantId::new(), TenantId::new());
    let apps = [NodeId::new(), NodeId::new(), NodeId::new()];
    let tele = |t, app| event(t, app, Charged::App, Meter::TelemetryBytes, 1);
    sink.record(tele(a, apps[0])).await.unwrap();
    sink.record(tele(a, apps[1])).await.unwrap();
    // Space `a` is at its share: a new counter or a per-event action is refused.
    assert!(sink.hold(tele(a, apps[2])).await.is_err());
    let cert = event(a, apps[0], Charged::App, Meter::DomainCertificates, 1);
    assert!(sink.hold(cert).await.is_err());
    // Counters already waiting in `a`'s open batch can still be held; a dropped hold adds nothing.
    let h1 = sink.hold(tele(a, apps[0])).await.unwrap();
    let h2 = sink.hold(tele(a, apps[1])).await.unwrap();
    drop(h2);
    h1.commit();
    // A flush while a zero-row hold is live still flushes other spaces and marks `a`'s open batch
    // draining so the next flush cannot be starved.
    sink.record(tele(b, apps[2])).await.unwrap();
    let h3 = sink.hold(tele(a, apps[0])).await.unwrap();
    assert_eq!(sink.flush().await.stored, 1);
    assert_eq!((bytes(&*store, a).await, bytes(&*store, b).await), (0, 1));
    assert!(sink.hold(tele(a, apps[0])).await.is_err());
    h3.commit();
    assert_eq!(sink.flush().await.stored, 1);
    assert_eq!(bytes(&*store, a).await, 4);
    // Once flushed, new counters have room again.
    sink.hold(tele(a, apps[2])).await.unwrap().commit();
    assert_eq!(sink.flush().await.stored, 1);
    assert_eq!(bytes(&*store, a).await, 5);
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
both!(
    aggregates,
    delivers_again,
    replicas_add_up,
    tenants_are_apart,
    storage_days,
    suspensions_and_locks,
    gives_up_old_batches,
    counts_requests_once,
    counts_runs_once,
    full_buffer_holds_open_counters,
);

/// Only the app or a deployer pays: any other principal (a visitor's share link, an app) is
/// refused, also when the event skips [`Charged::deployer`].
#[tokio::test]
async fn never_records_a_visitor() {
    let store = Arc::new(MemoryUsageStore::new());
    let sink = BufferedSink::new(store.clone());
    let (t, app) = (TenantId::new(), NodeId::new());
    for kind in [
        PrincipalKind::ShareLink,
        PrincipalKind::App,
        PrincipalKind::Group,
    ] {
        let mut actor = agent(UserId::new());
        actor.actor.kind = kind;
        let e = event(t, app, Charged::Deployer { actor }, Meter::EgressBytes, 1);
        assert!(sink.record(e).await.is_err(), "{kind:?}");
    }
    let e = event(t, app, Charged::App, Meter::EgressBytes, -1);
    assert!(sink.record(e).await.is_err());
    assert_eq!(sink.flush().await, Default::default());
}

/// What waits is bounded per tenant: a tenant that fills its share stops no other, and its own
/// counters that wait already go on.
#[tokio::test]
async fn a_tenant_fills_only_its_share() {
    let store = Arc::new(MemoryUsageStore::new());
    let room = Room {
        all: 3,
        shared: 2,
        tenant: 2,
        reserved: 1,
    };
    let sink = BufferedSink::with_room(store.clone(), room);
    let (a, b) = (TenantId::new(), TenantId::new());
    let apps = [NodeId::new(), NodeId::new(), NodeId::new()];
    let tele = |t, app| event(t, app, Charged::App, Meter::TelemetryBytes, 1);
    sink.record(tele(a, apps[0])).await.unwrap();
    sink.record(tele(a, apps[1])).await.unwrap();
    assert!(sink.record(tele(a, apps[2])).await.is_err());
    sink.record(tele(b, apps[2])).await.unwrap();
    // The ceiling: a third space gets no counter now.
    let c = TenantId::new();
    assert!(sink.record(tele(c, apps[2])).await.is_err());
    sink.record(tele(a, apps[0])).await.unwrap();
    sink.flush().await;
    sink.record(tele(a, apps[2])).await.unwrap();
    sink.flush().await;
    assert_eq!((bytes(&*store, a).await, bytes(&*store, b).await), (4, 1));
}

/// Card TELE-KEEP: an event with held room is always recorded, also when the buffer is flushed in
/// the meantime; without a commit nothing is recorded and the room is free again.
#[tokio::test]
async fn held_room_is_kept_until_the_commit() {
    let store = Arc::new(MemoryUsageStore::new());
    let room = Room {
        all: 2,
        shared: 2,
        tenant: 2,
        reserved: 2,
    };
    let sink = BufferedSink::with_room(store.clone(), room);
    let t = TenantId::new();
    let apps = [NodeId::new(), NodeId::new(), NodeId::new()];
    let tele = |app| event(t, app, Charged::App, Meter::TelemetryBytes, 1);
    let held = sink.hold(tele(apps[0])).await.unwrap();
    sink.record(tele(apps[1])).await.unwrap();
    // The held row counts: no other counter gets it.
    assert!(sink.record(tele(apps[2])).await.is_err());
    assert!(sink.hold(tele(apps[2])).await.is_err());
    held.commit();
    sink.flush().await;
    assert_eq!(bytes(&*store, t).await, 2);
    // A drop records nothing and gives the row back.
    drop(sink.hold(tele(apps[0])).await.unwrap());
    // The counter is open already: the commit gives the row back.
    sink.record(tele(apps[0])).await.unwrap();
    sink.hold(tele(apps[0])).await.unwrap().commit();
    // A flush takes the open counter before the commit: the event opens it again.
    let held = sink.hold(tele(apps[0])).await.unwrap();
    sink.flush().await;
    assert_eq!(bytes(&*store, t).await, 4);
    held.commit();
    // One row waits, so there is room for one more.
    sink.record(tele(apps[1])).await.unwrap();
    assert!(sink.record(tele(apps[2])).await.is_err());
    let e = event(t, apps[0], Charged::App, Meter::TelemetryBytes, -1);
    assert!(sink.hold(e).await.is_err());
    sink.flush().await;
    assert_eq!(bytes(&*store, t).await, 6);
}

/// Kimi's second re-check of TELE-KEEP: while the store does not answer, events with held room
/// never add up to more rows than the buffer may keep.
#[tokio::test]
async fn held_room_never_passes_the_limit() {
    let store = Arc::new(MemoryUsageStore::new());
    let room = Room {
        all: 3,
        shared: 3,
        tenant: 3,
        reserved: 3,
    };
    let sink = BufferedSink::with_room(Faulty::new(store.clone(), 100), room);
    let (t, app) = (TenantId::new(), NodeId::new());
    let tele = || event(t, app, Charged::App, Meter::TelemetryBytes, 1);
    let mut taken = 0;
    for _ in 0..10 {
        // An open counter, held again, and a failed flush before the commit.
        let _ = sink.record(tele()).await;
        let held = sink.hold(tele()).await;
        let waiting = sink.flush().await.waiting;
        assert!(waiting <= room.all, "{waiting} batches wait");
        if let Ok(held) = held {
            held.commit();
            taken += 1;
        }
    }
    assert!(taken < 10, "a full buffer must refuse");
    assert!(sink.flush().await.waiting <= room.all);
}

#[test]
fn names_hours_and_months() {
    for m in Meter::ALL {
        assert_eq!(Meter::parse(m.as_str()), Some(m));
        assert_eq!(serde_json::to_value(m).unwrap(), m.as_str());
    }
    assert_eq!(Meter::parse("visitors"), None);
    let at = datetime!(2027-01-01 01:30 +02:00);
    assert_eq!(hour_of(at), datetime!(2026-12-31 23:00 UTC));
    assert_eq!(month_of(at), MONTH);
}

/// The policy of every table keeps another tenant out of a tenant's transaction, and the
/// queries filter by tenant without it too.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_keeps_tenants_apart_twice(pool: PgPool) {
    let store = PgUsageStore::new(pool.clone());
    let (a, b, app) = (TenantId::new(), TenantId::new(), NodeId::new());
    let mut of_a = batch(a, app, 5);
    of_a.events.push(store::EventRow {
        id: Uuid::now_v7(),
        app,
        deployment: None,
        meter: Meter::Migrations,
        payer: Payer::App,
        quantity: 1,
        at: HOUR,
    });
    store.apply(&of_a).await.unwrap();
    let day = date!(2026 - 12 - 10);
    let claim = claimed(&store, a, day, HOUR).await;
    store.put_storage_day(a, day, claim, 5).await.unwrap();
    let run = RunUse {
        instance: crate::runtime::InstanceId::new(),
        started: HOUR,
        app,
        payer: Payer::App,
        live: false,
        so_far: RunSoFar {
            seconds: 60,
            until: HOUR + time::Duration::minutes(1),
            memory_mb: 1,
        },
    };
    store.add_runs(a, &[run]).await.unwrap();
    let suspended = |tenant| Suspension { tenant, app };
    store.add_suspension(suspended(a)).await.unwrap();
    let slot = SlotHour {
        deployment: Uuid::now_v7(),
        gateway: Uuid::now_v7(),
        slot_at: HOUR,
        app,
        hour: HOUR,
    };
    let slots = SlotCounts::from([(slot, 3)]);
    store.add_slots(a, &slots).await.unwrap();
    let tables = [
        "app_usage_hours",
        "app_usage_events",
        "app_usage_batches",
        "app_storage_days",
        "app_usage_suspensions",
        "app_usage_slots",
        "app_usage_runs",
    ];
    for t in tables {
        for (who, some) in [(a, true), (b, false)] {
            let mut tx = crate::journal::postgres::begin_tenant(&pool, who)
                .await
                .unwrap();
            let n: i64 =
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from {t}")))
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
            assert_eq!(n > 0, some, "{t}");
        }
    }
    for t in tables {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "alter table {t} no force row level security"
        )))
        .execute(&pool)
        .await
        .unwrap();
    }
    assert_eq!(bytes(&store, b).await, 0);
    assert!(store.counters(b, MONTH, NEXT).await.unwrap().is_empty());
    assert!(store.events(b, app, 10).await.unwrap().is_empty());
    assert_eq!(store.storage_bytes(b).await.unwrap(), None);
    store.remove_suspension(suspended(b)).await.unwrap();
    assert_eq!(store.suspensions().await.unwrap(), [suspended(a)]);
    store.add_slots(b, &slots).await.unwrap();
    let of_b = store.totals(b, MONTH, NEXT).await.unwrap();
    assert_eq!(of_b.get(Meter::Requests), 3, "b's own slot");
    store.add_runs(b, &[run]).await.unwrap();
    let of_b = store.totals(b, MONTH, NEXT).await.unwrap();
    assert_eq!(of_b.instance_seconds(), 60, "b's own run");
    assert!(!store.put_storage_day(b, day, claim, 1).await.unwrap());
}
