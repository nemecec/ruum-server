//! The stored usage: one conformance suite for the memory and the Postgres store, the buffered
//! sink over both, and the Postgres-only parts (row-level security, the roll-up).

use super::buffer::BufferedSink;
use super::memory::MemoryUsageStore;
use super::postgres::PgUsageStore;
use super::store::{Batch, Counter, Payer, SNAPSHOT_LEASE, Totals, UsageStore};
use super::*;
use crate::actor::PrincipalRef;
use crate::ids::{PrincipalId, UserId};
use sqlx::PgPool;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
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
        counters: [(c, q)].into(),
        events: Vec::new(),
    }
}

async fn bytes(store: &dyn UsageStore, tenant: TenantId) -> i64 {
    let t = store.totals(tenant, MONTH, NEXT).await.unwrap();
    t.get(Meter::TelemetryBytes)
}

/// Loses the answer of the first `lose` writes after the store took them.
struct LostAnswers {
    inner: Arc<dyn UsageStore>,
    lose: AtomicU32,
}

#[async_trait]
impl UsageStore for LostAnswers {
    async fn apply(&self, batch: &Batch) -> Result<bool> {
        let r = self.inner.apply(batch).await?;
        if self
            .lose
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(Error::Internal("the answer is lost".into()));
        }
        Ok(r)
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
        self.inner.all_totals(a, b).await
    }
    async fn roll_up_requests(&self, now: OffsetDateTime) -> Result<u64> {
        self.inner.roll_up_requests(now).await
    }
    async fn claim_storage_day(
        &self,
        t: TenantId,
        d: time::Date,
        now: OffsetDateTime,
    ) -> Result<bool> {
        self.inner.claim_storage_day(t, d, now).await
    }
    async fn put_storage_day(
        &self,
        t: TenantId,
        d: time::Date,
        b: i64,
        now: OffsetDateTime,
    ) -> Result<()> {
        self.inner.put_storage_day(t, d, b, now).await
    }
    async fn storage_bytes(&self, t: TenantId) -> Result<Option<i64>> {
        self.inner.storage_bytes(t).await
    }
    async fn suspensions(&self) -> Result<Vec<(TenantId, NodeId)>> {
        self.inner.suspensions().await
    }
    async fn add_suspension(&self, t: TenantId, a: NodeId) -> Result<()> {
        self.inner.add_suspension(t, a).await
    }
    async fn remove_suspension(&self, t: TenantId, a: NodeId) -> Result<()> {
        self.inner.remove_suspension(t, a).await
    }
    async fn prune_batches(&self, before: OffsetDateTime) -> Result<u64> {
        self.inner.prune_batches(before).await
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

    let lossy = Arc::new(LostAnswers {
        inner: store.clone(),
        lose: AtomicU32::new(2),
    });
    let sink = BufferedSink::new(lossy);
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
    assert!(store.claim_storage_day(a, day, now).await.unwrap());
    store.put_storage_day(a, day, 50, now).await.unwrap();
    assert_eq!(store.storage_bytes(b).await.unwrap(), None);
    store.add_suspension(a, app).await.unwrap();
    store.remove_suspension(b, app).await.unwrap();
    assert!(store.suspensions().await.unwrap().contains(&(a, app)));
}

/// One process takes a day's snapshot; a claim that was not finished runs out.
async fn storage_days(store: Arc<dyn UsageStore>) {
    let (t, day) = (TenantId::new(), date!(2026 - 12 - 10));
    let (one, two) = tokio::join!(
        store.claim_storage_day(t, day, HOUR),
        store.claim_storage_day(t, day, HOUR)
    );
    assert!(one.unwrap() ^ two.unwrap(), "one claim");
    assert_eq!(store.storage_bytes(t).await.unwrap(), None);
    let late = HOUR + SNAPSHOT_LEASE;
    assert!(store.claim_storage_day(t, day, late).await.unwrap());
    store.put_storage_day(t, day, 50, late).await.unwrap();
    let later = late + SNAPSHOT_LEASE;
    assert!(!store.claim_storage_day(t, day, later).await.unwrap());
    let next = date!(2026 - 12 - 11);
    assert!(store.claim_storage_day(t, next, later).await.unwrap());
    // The newest finished snapshot counts while the next one is measured.
    assert_eq!(store.storage_bytes(t).await.unwrap(), Some(50));
    store.put_storage_day(t, next, 20, later).await.unwrap();
    assert_eq!(store.storage_bytes(t).await.unwrap(), Some(20));
}

async fn suspensions_and_pruning(store: Arc<dyn UsageStore>) {
    let (t, app) = (TenantId::new(), NodeId::new());
    store.add_suspension(t, app).await.unwrap();
    store.add_suspension(t, app).await.unwrap();
    assert_eq!(store.suspensions().await.unwrap(), [(t, app)]);
    store.remove_suspension(t, app).await.unwrap();
    assert!(store.suspensions().await.unwrap().is_empty());

    let b = batch(t, app, 1);
    store.apply(&b).await.unwrap();
    let hour = time::Duration::hours(1);
    let now = crate::now();
    assert_eq!(store.prune_batches(now - hour).await.unwrap(), 0);
    assert!(!store.apply(&b).await.unwrap());
    assert_eq!(store.prune_batches(now + hour).await.unwrap(), 1);
    assert_eq!(bytes(&*store, t).await, 1, "the counters stay");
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
    suspensions_and_pruning,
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

/// The buffer is bounded; counters that exist go on.
#[tokio::test]
async fn the_buffer_is_bounded() {
    let store = Arc::new(MemoryUsageStore::new());
    let sink = BufferedSink::with_max(store.clone(), 2);
    let t = TenantId::new();
    let apps = [NodeId::new(), NodeId::new(), NodeId::new()];
    let tele = |app| event(t, app, Charged::App, Meter::TelemetryBytes, 1);
    sink.record(tele(apps[0])).await.unwrap();
    sink.record(tele(apps[1])).await.unwrap();
    assert!(sink.record(tele(apps[2])).await.is_err());
    sink.record(tele(apps[0])).await.unwrap();
    sink.flush().await;
    sink.record(tele(apps[2])).await.unwrap();
    sink.flush().await;
    assert_eq!(bytes(&*store, t).await, 4);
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
    store.put_storage_day(a, day, 5, HOUR).await.unwrap();
    store.add_suspension(a, app).await.unwrap();
    let tables = [
        "app_usage_hours",
        "app_usage_events",
        "app_usage_batches",
        "app_storage_days",
        "app_usage_suspensions",
    ];
    for t in tables {
        for (who, want) in [(a, 1i64), (b, 0)] {
            let mut tx = crate::journal::postgres::begin_tenant(&pool, who)
                .await
                .unwrap();
            let n: i64 =
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!("select count(*) from {t}")))
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
            assert_eq!(n, want, "{t}");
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
    store.remove_suspension(b, app).await.unwrap();
    assert_eq!(store.suspensions().await.unwrap(), [(a, app)]);
}

/// The request counters are set from the gateways' counts: several gateways and slots add up,
/// and any number of roll-ups by any number of replicas gives the same number.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_rolls_up_the_gateway_counts(pool: PgPool) {
    // Only the counts matter here: no app rows.
    let fks: Vec<String> = sqlx::query_scalar(
        "select conname::text from pg_constraint \
         where conrelid = 'app_gateway_metrics'::regclass and contype = 'f'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    for fk in fks {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "alter table app_gateway_metrics drop constraint \"{fk}\""
        )))
        .execute(&pool)
        .await
        .unwrap();
    }
    let (a, b, app) = (TenantId::new(), TenantId::new(), NodeId::new());
    let (deployment, gateways) = (Uuid::now_v7(), [Uuid::now_v7(), Uuid::now_v7()]);
    let put = |t: TenantId, gw: Uuid, minutes: i64, n: i64| {
        let pool = pool.clone();
        async move {
            let mut tx = crate::journal::postgres::begin_tenant(&pool, t)
                .await
                .unwrap();
            sqlx::query(
                "insert into app_gateway_metrics (tenant_id, app_node_id, deployment_id, \
                   gateway_id, slot_at, requests) values ($1, $2, $3, $4, $5, $6) \
                 on conflict (tenant_id, app_node_id, deployment_id, gateway_id, slot_at) \
                 do update set requests = excluded.requests",
            )
            .bind(t)
            .bind(app.0)
            .bind(deployment)
            .bind(gw)
            .bind(HOUR + time::Duration::minutes(minutes))
            .bind(n)
            .execute(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
    };
    put(a, gateways[0], 5, 10).await;
    put(a, gateways[1], 5, 20).await;
    put(a, gateways[0], 25, 3).await;
    put(a, gateways[0], -10, 7).await;
    put(a, gateways[0], -100, 1000).await;
    put(b, gateways[0], 5, 100).await;
    let (one, two) = (
        PgUsageStore::new(pool.clone()),
        PgUsageStore::new(pool.clone()),
    );
    let now = HOUR + time::Duration::minutes(40);
    let (x, y) = tokio::join!(one.roll_up_requests(now), two.roll_up_requests(now));
    assert_eq!(x.unwrap() + y.unwrap(), 3);
    assert_eq!(one.roll_up_requests(now).await.unwrap(), 0, "nothing new");
    let requests = async |t| {
        let rows = one.counters(t, MONTH, NEXT).await.unwrap();
        assert!(
            rows.iter()
                .all(|(c, _)| c.meter == Meter::Requests && c.payer == Payer::App && c.app == app)
        );
        rows.iter().map(|(c, q)| (c.hour, *q)).collect::<Vec<_>>()
    };
    let before = HOUR - time::Duration::hours(1);
    assert_eq!(requests(a).await, [(before, 7), (HOUR, 33)]);
    assert_eq!(requests(b).await, [(HOUR, 100)]);

    // A slot grows; a pruned slot never lowers the counter.
    put(a, gateways[0], 25, 9).await;
    assert_eq!(two.roll_up_requests(now).await.unwrap(), 1);
    assert_eq!(requests(a).await, [(before, 7), (HOUR, 39)]);
    let mut tx = crate::journal::postgres::begin_tenant(&pool, a)
        .await
        .unwrap();
    sqlx::query("delete from app_gateway_metrics where gateway_id = $1")
        .bind(gateways[1])
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(two.roll_up_requests(now).await.unwrap(), 0);
    assert_eq!(requests(a).await, [(before, 7), (HOUR, 39)]);
}
