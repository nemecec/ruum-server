//! One conformance suite for both stores, then what only Postgres can show: locks, row-level security,
//! the triggers of an erasure, and what a dump of the tables holds.

mod nodes;
mod resend;

use super::memory::MemoryEventStore;
use super::postgres::PgEventStore;
use super::*;
use crate::actor::Actor as By;
use crate::apps::roles::conformance::tests::{pg_app, pg_tenant};
use crate::audit::memory::MemoryAuditLog;
use crate::audit::postgres::PgAuditLog;
use crate::audit::{AuditEntry, AuditQuery};
use crate::journal::EventType;
use crate::journal::memory::MemoryJournal;
use crate::privacy::keys::{LocalKekWrapper, MemoryTenantKeyStore, PgTenantKeyStore};
use std::collections::HashSet;

const DAY: Duration = Duration::from_secs(24 * 3600);
const LONG: Duration = Duration::from_secs(600);
const TOPIC: &str = "orders.created";
const SCOPE: &str = "orders.read";
const TABLES: [&str; 7] = [
    "app_event_subscriptions",
    "app_events",
    "app_event_deliveries",
    "app_event_usage",
    "app_event_rates",
    "app_event_erased_people",
    "app_event_erasure_jobs",
];

/// What the rows of a tenant say, counted anew.
#[derive(Debug, Default, PartialEq, Eq)]
struct Seen {
    /// Deliveries by state and reason.
    deliveries: Vec<(DeliveryState, Option<String>)>,
    /// Events with content, and those that lost it.
    events: usize,
    emptied: usize,
    /// Events with an idempotency key.
    keys: usize,
    people: Vec<UserId>,
    subscriptions: usize,
    stored: i64,
}

impl Seen {
    fn count(&self, state: DeliveryState) -> usize {
        self.deliveries.iter().filter(|d| d.0 == state).count()
    }
}

type Entry = (EventType, serde_json::Value, Option<NodeId>, Uuid);

/// Two replicas over the same rows.
struct Pair {
    a: Arc<dyn EventStore>,
    b: Arc<dyn EventStore>,
    audit: Arc<dyn AuditLog>,
    memory: Option<(Arc<MemoryEventStore>, Arc<MemoryJournal>)>,
    pool: Option<sqlx::PgPool>,
}

fn memory() -> Pair {
    let journal = Arc::new(MemoryJournal::default());
    let store = Arc::new(MemoryEventStore::new(Some(journal.clone())));
    let audit = Arc::new(MemoryAuditLog::default());
    store.set_audit(audit.clone());
    Pair {
        a: store.clone(),
        b: store.clone(),
        audit,
        memory: Some((store, journal)),
        pool: None,
    }
}

fn postgres(pool: &sqlx::PgPool) -> Pair {
    let store = || Arc::new(PgEventStore::new(pool.clone()).with_fresh_total());
    Pair {
        a: store(),
        b: store(),
        audit: Arc::new(PgAuditLog::new(pool.clone())),
        memory: None,
        pool: Some(pool.clone()),
    }
}

async fn system(pool: &sqlx::PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("set local ruum.system = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

impl Pair {
    async fn tenant(&self) -> (TenantId, UserId) {
        match &self.pool {
            Some(pool) => pg_tenant(pool).await,
            None => (TenantId::new(), UserId::new()),
        }
    }

    async fn apps<const N: usize>(&self, t: TenantId, u: UserId) -> [NodeId; N] {
        let mut apps = [NodeId::new(); N];
        for app in &mut apps {
            *app = match &self.pool {
                Some(pool) => pg_app(pool, t, u).await,
                None => NodeId::new(),
            };
        }
        apps
    }

    /// Lets `by` go by for all rows. It runs beside the store in `postgres_all_at_once_never_deadlocks`,
    /// so it takes its locks in the order of the store (the docs of `apps::events`).
    async fn age(&self, by: Duration) {
        if let Some((m, _)) = &self.memory {
            m.age(by);
        }
        let Some(pool) = &self.pool else { return };
        let mut tx = system(pool).await;
        sqlx::query("select 1 from app_event_usage order by tenant_id for no key update")
            .execute(&mut *tx)
            .await
            .unwrap();
        let rates =
            "select 1 from app_event_rates order by tenant_id, app_node_id for no key update";
        sqlx::query(rates).execute(&mut *tx).await.unwrap();
        let rows = "select 1 from app_event_subscriptions order by tenant_id, id for no key update";
        sqlx::query(rows).execute(&mut *tx).await.unwrap();
        for sql in [
            "update app_event_usage set window_at = window_at - $1",
            "update app_event_rates set window_at = window_at - $1",
            "update app_event_subscriptions set active_since = active_since - $1, \
                    ended_at = ended_at - $1, paused_until = paused_until - $1",
            "update app_event_deliveries set next_try = next_try - $1, last_try = last_try - $1, \
                    lease_until = lease_until - $1, queued_at = queued_at - $1, \
                    finished_at = finished_at - $1",
            "update app_events set published_at = published_at - $1",
            "update app_event_erased_people set erased_at = erased_at - $1",
        ] {
            sqlx::query(sql)
                .bind(sqlx::postgres::types::PgInterval {
                    months: 0,
                    days: 0,
                    microseconds: by.as_micros() as i64,
                })
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
    }

    /// The rows of the tenant. Also checks that every kept count is the true one.
    async fn seen(&self, t: TenantId) -> Seen {
        if let Some((m, _)) = &self.memory {
            return m.seen(t);
        }
        let mut tx = system(self.pool.as_ref().unwrap()).await;
        let wrong: i64 = sqlx::query_scalar(
            "select (select count(*) from app_events e where tenant_id = $1 and open <> \
                 (select count(*) from app_event_deliveries d where d.tenant_id = $1 \
                  and d.event_id = e.id and state in ('waiting', 'leased', 'dead'))) \
             + (select count(*) from app_event_subscriptions s where tenant_id = $1 and waiting <> \
                 (select count(*) from app_event_deliveries d where d.tenant_id = $1 \
                  and d.subscription_id = s.id and state in ('waiting', 'leased'))) \
             + (select count(*) from app_event_usage u where tenant_id = $1 and stored_bytes <> \
                 (select coalesce(sum(length(content)), 0) + 512 * count(*) from app_events \
                  where tenant_id = $1) \
                 + (select 512 * count(*) from app_event_deliveries where tenant_id = $1))",
        )
        .bind(t)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(wrong, 0, "a kept count is wrong");
        let mut deliveries: Vec<(String, Option<String>)> =
            sqlx::query_as("select state, reason from app_event_deliveries where tenant_id = $1")
                .bind(t)
                .fetch_all(&mut *tx)
                .await
                .unwrap();
        deliveries.sort();
        let (events, emptied, keys, subscriptions, stored): (i64, i64, i64, i64, i64) = sqlx::query_as(
            "select (select count(*) from app_events where tenant_id = $1 and content is not null), \
                    (select count(*) from app_events where tenant_id = $1 and content is null), \
                    (select count(*) from app_events where tenant_id = $1 and key_hash is not null), \
                    (select count(*) from app_event_subscriptions where tenant_id = $1), \
                    coalesce((select stored_bytes from app_event_usage where tenant_id = $1), 0)",
        )
        .bind(t)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let mut deliveries: Vec<_> = deliveries
            .into_iter()
            .map(|(s, r)| (DeliveryState::parse(&s).unwrap(), r))
            .collect();
        deliveries.sort();
        Seen {
            deliveries,
            events: events as usize,
            emptied: emptied as usize,
            keys: keys as usize,
            people: sqlx::query_scalar(
                "select on_behalf_of from app_events where tenant_id = $1 \
                 and on_behalf_of is not null order by 1",
            )
            .bind(t)
            .fetch_all(&mut *tx)
            .await
            .unwrap(),
            subscriptions: subscriptions as usize,
            stored,
        }
    }

    /// `n` apps that all get `topic` of `publisher`.
    async fn subscribe(&self, t: TenantId, publisher: NodeId, apps: &[NodeId], topic: &str) {
        for app in apps {
            let wanted = [wanted("shop", topic, publisher, &[SCOPE])];
            let n = self.a.set_subscriptions(t, *app, &wanted).await.unwrap();
            assert_eq!(n, 1);
        }
    }

    /// The audit entries of published events.
    async fn audited(&self, t: TenantId) -> Vec<AuditEntry> {
        let ctx = Context {
            tenant: t,
            actor: By::user(UserId::new()),
            scope: None,
            idempotency_key: None,
        };
        let query = AuditQuery {
            action: Some("app.event_published".into()),
            ..AuditQuery::default()
        };
        self.audit.list(&ctx, query).await.unwrap().items
    }

    /// The journal of the tenant: type, data, node, person.
    async fn journal(&self, t: TenantId) -> Vec<Entry> {
        if let Some((_, journal)) = &self.memory {
            let entries = journal.entries(t).into_iter();
            return entries
                .map(|e| (e.event, e.data, e.node_id, e.actor.actor.id.0))
                .collect();
        }
        let mut tx = system(self.pool.as_ref().unwrap()).await;
        let rows: Vec<(String, serde_json::Value, Option<NodeId>, Uuid)> = sqlx::query_as(
            "select type, data, node_id, actor from journal where tenant_id = $1 order by seq",
        )
        .bind(t)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        let rows = rows.into_iter();
        rows.map(|(ty, data, node, by)| (EventType::from_wire(&ty), data, node, by))
            .collect()
    }

    async fn claim(&self, tenant_leases: u32) -> Vec<Claimed> {
        self.b.claim(&round(tenant_leases)).await.unwrap().0
    }

    /// Claims, starts and ends the only due delivery.
    async fn once(&self, outcome: Outcome) -> (Claimed, Done) {
        let mut claimed = self.claim(4).await;
        assert_eq!(claimed.len(), 1);
        let c = claimed.remove(0);
        assert!(self.a.start(&c.lease, START_LEASE).await.unwrap().is_some());
        let done = self.b.done(&c.lease, outcome).await.unwrap().unwrap();
        (c, done)
    }
}

impl MemoryEventStore {
    fn seen(&self, t: TenantId) -> Seen {
        self.look(t, |(deliveries, events), subscriptions, stored| {
            let mut people: Vec<UserId> = events.iter().filter_map(|e| e.1).collect();
            people.sort();
            let mut deliveries = deliveries;
            deliveries.sort();
            Seen {
                deliveries,
                emptied: events.iter().filter(|e| e.0).count(),
                events: events.iter().filter(|e| !e.0).count(),
                keys: events.iter().filter(|e| e.2).count(),
                people,
                subscriptions,
                stored,
            }
        })
    }
}

fn wanted(binding: &str, topic: &str, app: NodeId, scopes: &[&str]) -> WantedSubscription {
    WantedSubscription {
        binding: binding.into(),
        topic: topic.into(),
        source: EventSource::App {
            app,
            api: "orders".into(),
            scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
        },
    }
}

fn round(tenant_leases: u32) -> ClaimRound {
    ClaimRound {
        limit: 128,
        tenant_leases,
        lease: CLAIM_LEASE,
        after: None,
    }
}

fn event(t: TenantId, app: NodeId) -> NewEvent {
    NewEvent {
        tenant: t,
        app,
        id: Uuid::now_v7(),
        topic: TOPIC.into(),
        scope: SCOPE.into(),
        on_behalf_of: None,
        trace: None,
        content: vec![7; 28],
        key_hash: None,
        content_hash: [1; 32],
    }
}

fn limits() -> EventLimits {
    EventLimits {
        app_rate: 1_000_000,
        tenant_rate: 1_000_000,
        ..EventLimits::of(Plan::Team)
    }
}

fn failed(reason: &'static str) -> Outcome {
    Outcome::Failed {
        status: Some(500),
        reason,
        retry_after: None,
    }
}

fn subscribers(p: Published) -> u32 {
    match p {
        Published::Accepted {
            subscribers,
            repeated: false,
            ..
        } => subscribers,
        other => panic!("{other:?}"),
    }
}

// -------------------------------------------------------------------------------------- suite

async fn matching_and_subscriptions(h: &Pair) {
    let (t, u) = h.tenant().await;
    let [shop, one, two, folder] = h.apps(t, u).await;
    let publish = async |topic: &str, scope: &str| {
        let e = NewEvent {
            topic: topic.into(),
            scope: scope.into(),
            ..event(t, shop)
        };
        subscribers(h.a.publish(&e, &limits()).await.unwrap())
    };
    assert_eq!(publish(TOPIC, SCOPE).await, 0, "nobody listens");
    assert_eq!(h.seen(t).await, Seen::default(), "so nothing is stored");

    let all = [
        wanted("shop", TOPIC, shop, &[SCOPE]),
        wanted("shop", "orders.*", shop, &[SCOPE]),
        wanted("other", TOPIC, two, &[SCOPE]),
        WantedSubscription {
            binding: "files".into(),
            topic: "node.created".into(),
            source: EventSource::Node(folder),
        },
    ];
    assert_eq!(h.a.set_subscriptions(t, one, &all).await.unwrap(), 4);
    assert_eq!(h.b.set_subscriptions(t, one, &all).await.unwrap(), 4);
    assert_eq!(h.seen(t).await.subscriptions, 4, "the same rows");
    assert_eq!(publish(TOPIC, SCOPE).await, 2, "the topic and the pattern");
    assert_eq!(publish("orders.paid.eu", SCOPE).await, 1);
    assert_eq!(
        publish("orders.paid", "orders.finance").await,
        0,
        "no scope"
    );
    assert_eq!(publish("orders", SCOPE).await, 0);
    let foreign = NewEvent {
        topic: "node.created".into(),
        ..event(t, folder)
    };
    let p = h.a.publish(&foreign, &limits()).await.unwrap();
    assert_eq!(subscribers(p), 0, "an app makes no event of Ruum's own");

    // A subscription that goes keeps its waiting delivery, gets nothing new and is not claimed.
    assert_eq!(h.a.set_subscriptions(t, one, &all[2..]).await.unwrap(), 2);
    assert_eq!(publish(TOPIC, SCOPE).await, 0);
    assert!(h.claim(4).await.is_empty());
    assert_eq!(h.seen(t).await.count(DeliveryState::Waiting), 3);
    // It comes back: what waited goes on.
    assert_eq!(h.a.set_subscriptions(t, one, &all).await.unwrap(), 4);
    assert_eq!(h.seen(t).await.subscriptions, 4);
    let claimed = h.claim(4).await;
    assert_eq!(claimed.len(), 2);
    // Another target under the same binding name is another subscription.
    let moved = [wanted("shop", TOPIC, two, &[SCOPE])];
    assert_eq!(h.a.set_subscriptions(t, one, &moved).await.unwrap(), 1);
    assert_eq!(h.seen(t).await.subscriptions, 5);
    let started = h.a.start(&claimed[0].lease, LONG).await.unwrap();
    assert!(started.is_none(), "the subscription ended after the claim");
}

/// Card R-6b2: what an app receives never goes further than its bindings.
async fn bindings_that_end_or_lose_a_scope(h: &Pair) {
    const FINANCE: &str = "orders.finance";
    let (t, u) = h.tenant().await;
    let [shop, folder, one, two] = h.apps(t, u).await;
    let files = WantedSubscription {
        binding: "files".into(),
        topic: "node.created".into(),
        source: EventSource::Node(folder),
    };
    let all = [wanted("shop", "orders.*", shop, &[SCOPE, FINANCE]), files];
    h.a.set_subscriptions(t, one, &all).await.unwrap();
    h.subscribe(t, shop, &[two], TOPIC).await;
    let publish = async |scope: &str| {
        let e = NewEvent {
            scope: scope.into(),
            ..event(t, shop)
        };
        subscribers(h.a.publish(&e, &limits()).await.unwrap())
    };
    let held = |scopes: &[&str]| HeldBinding {
        name: "shop".into(),
        source: wanted("shop", TOPIC, shop, scopes).source,
    };
    let of = async |of: SubscriptionsOf| {
        let mut found = h.b.subscriptions(t, of).await.unwrap();
        found.sort_by(|x, y| x.1.binding.cmp(&y.1.binding));
        found
    };
    assert_eq!(of(SubscriptionsOf::Receiver(one)).await.len(), 2);
    assert_eq!(of(SubscriptionsOf::Publisher(shop)).await.len(), 2);
    assert_eq!(of(SubscriptionsOf::Publisher(folder)).await, []);
    let mut both = [one, two];
    both.sort();
    let apps = h.a.subscribed_apps(t, None, 1).await.unwrap();
    assert_eq!(apps, both[..1]);
    let apps = h.a.subscribed_apps(t, Some(both[0]), 9).await.unwrap();
    assert_eq!(apps, both[1..]);

    // Nothing changes while both bindings are there, also when one has more scopes now.
    let node = HeldBinding {
        name: "files".into(),
        source: EventSource::Node(folder),
    };
    let more = [held(&[FINANCE, "orders.more", SCOPE]), node];
    assert_eq!(h.a.keep_subscriptions(t, one, &more).await.unwrap(), 0);
    assert_eq!(of(SubscriptionsOf::Receiver(one)).await[1].1, all[0]);

    // One binding ends, the other loses a scope. The event of that scope waited first.
    assert_eq!(publish(FINANCE).await, 1);
    assert_eq!(publish(SCOPE).await, 2);
    let less = [held(&[SCOPE, "orders.more"])];
    assert_eq!(h.a.keep_subscriptions(t, one, &less).await.unwrap(), 2);
    assert_eq!(h.a.keep_subscriptions(t, one, &less).await.unwrap(), 0);
    let left = (one, wanted("shop", "orders.*", shop, &[SCOPE]));
    assert_eq!(of(SubscriptionsOf::Receiver(one)).await, [left]);
    assert_eq!(publish(FINANCE).await, 0);
    let claimed = h.claim(4).await;
    assert_eq!(claimed.len(), 2);
    let dead = (DeliveryState::Dead, Some("subscription_ended".to_owned()));
    assert!(h.seen(t).await.deliveries.contains(&dead));
    // It loses the last scope after the claim: the app is not called.
    assert_eq!(
        h.a.keep_subscriptions(t, one, &[held(&[])]).await.unwrap(),
        1
    );
    for c in &claimed {
        let started = h.a.start(&c.lease, LONG).await.unwrap();
        match started {
            Some(Item::Event(e)) => assert_eq!((c.app, e.scope.as_str()), (two, SCOPE)),
            None => assert_eq!(c.app, one),
            other => panic!("{other:?}"),
        }
    }
    // The same name with another target, another API or another name holds nothing.
    let mut api = held(&[SCOPE]);
    if let EventSource::App { api, .. } = &mut api.source {
        *api = "billing".into();
    }
    let elsewhere = HeldBinding {
        name: "shop".into(),
        source: wanted("shop", TOPIC, folder, &[SCOPE]).source,
    };
    let renamed = HeldBinding {
        name: "store".into(),
        ..held(&[SCOPE])
    };
    let held = [api, elsewhere, renamed];
    assert_eq!(h.a.keep_subscriptions(t, two, &held).await.unwrap(), 1);
    assert_eq!(of(SubscriptionsOf::Receiver(two)).await, []);
    assert_eq!(h.a.subscribed_apps(t, None, 9).await.unwrap(), [one]);
}

/// A claim ends the deliveries of a lost scope in steps, and then comes to what is left.
async fn lost_scopes_in_steps(h: &Pair) {
    let (t, u) = h.tenant().await;
    let [shop, one] = h.apps(t, u).await;
    let both = [wanted("shop", TOPIC, shop, &[SCOPE, "orders.finance"])];
    h.a.set_subscriptions(t, one, &both).await.unwrap();
    for i in 0..=LOST_PER_CLAIM + 1 {
        let e = NewEvent {
            scope: if i <= LOST_PER_CLAIM {
                "orders.finance"
            } else {
                SCOPE
            }
            .into(),
            ..event(t, shop)
        };
        h.a.publish(&e, &limits()).await.unwrap();
    }
    let less = [wanted("shop", TOPIC, shop, &[SCOPE])];
    h.a.set_subscriptions(t, one, &less).await.unwrap();
    assert!(h.claim(4).await.is_empty());
    assert_eq!(h.seen(t).await.count(DeliveryState::Dead), LOST_PER_CLAIM);
    let (_, done) = h.once(Outcome::Delivered).await;
    assert_eq!((done.state, done.more), (DeliveryState::Delivered, false));
    assert_eq!(
        h.seen(t).await.count(DeliveryState::Dead),
        LOST_PER_CLAIM + 1
    );
}

async fn idempotency(h: &Pair) {
    let (t, u) = h.tenant().await;
    let [shop, one, second] = h.apps(t, u).await;
    h.subscribe(t, shop, &[one], TOPIC).await;
    let first = NewEvent {
        key_hash: Some([9; 32]),
        ..event(t, shop)
    };
    let again = NewEvent {
        id: Uuid::now_v7(),
        ..first.clone()
    };
    let other = NewEvent {
        id: Uuid::now_v7(),
        content_hash: [2; 32],
        ..first.clone()
    };
    // Many publishers with one key: one event.
    let tasks: Vec<_> = (0..16)
        .map(|i| {
            let s = if i % 2 == 0 { h.a.clone() } else { h.b.clone() };
            let e = NewEvent {
                id: Uuid::now_v7(),
                ..first.clone()
            };
            tokio::spawn(async move { s.publish(&e, &limits()).await.unwrap() })
        })
        .collect();
    let mut answers = HashSet::new();
    let mut new = 0;
    for task in tasks {
        let Published::Accepted {
            event,
            subscribers: 1,
            repeated,
        } = task.await.unwrap()
        else {
            panic!("refused");
        };
        answers.insert(event);
        new += u32::from(!repeated);
    }
    assert_eq!((answers.len(), new, h.seen(t).await.events), (1, 1, 1));
    let p = h.a.publish(&other, &limits()).await.unwrap();
    assert_eq!(p, Published::KeyReused);
    // The key of another app is another key.
    h.subscribe(t, second, &[one], TOPIC).await;
    let foreign = NewEvent {
        app: second,
        ..other.clone()
    };
    assert_eq!(
        subscribers(h.a.publish(&foreign, &limits()).await.unwrap()),
        1
    );
    h.age(DAY - Duration::from_secs(60)).await;
    let p = h.a.publish(&other, &limits()).await.unwrap();
    assert_eq!(p, Published::KeyReused, "kept for 24 hours");
    h.age(Duration::from_secs(120)).await;
    let p = h.b.publish(&again, &limits()).await.unwrap();
    // The subscription to `second` replaced the first one.
    assert_eq!(subscribers(p), 0);
}

async fn rates(h: &Pair) {
    let (t, u) = h.tenant().await;
    let [one, two, receiver] = h.apps(t, u).await;
    h.subscribe(t, one, &[receiver], TOPIC).await;
    let l = EventLimits {
        app_rate: 40,
        tenant_rate: 60,
        ..limits()
    };
    // 16 publishers on two stores; those of `two` have no subscriber and count too.
    for (app, want) in [(one, 40), (two, 20)] {
        let accepted = publish_many(h, 16, 5, &l, move |_| event(t, app)).await;
        assert_eq!(accepted.0, want);
    }
    let Published::RateLimited(wait) = h.a.publish(&event(t, one), &l).await.unwrap() else {
        panic!("over the rate");
    };
    assert!(wait <= RATE_WINDOW && wait >= Duration::from_secs(1));
    assert_eq!(h.seen(t).await.events, 40, "a refused event is not stored");
    h.age(RATE_WINDOW).await;
    assert_eq!(
        subscribers(h.a.publish(&event(t, one), &l).await.unwrap()),
        1
    );
}

/// `publishers` tasks on two stores publish `each` events. How many were accepted, and refused for
/// the storage.
async fn publish_many(
    h: &Pair,
    publishers: usize,
    each: usize,
    l: &EventLimits,
    make: impl Fn(usize) -> NewEvent + Clone + Send + Sync + 'static,
) -> (usize, usize) {
    let tasks: Vec<_> = (0..publishers)
        .map(|i| {
            let store = if i % 2 == 0 { h.a.clone() } else { h.b.clone() };
            let (l, make) = (l.clone(), make.clone());
            tokio::spawn(async move {
                let (mut accepted, mut full) = (0, 0);
                for n in 0..each {
                    match publish_patiently(&*store, &make(i * each + n), &l).await {
                        Published::Accepted { .. } => accepted += 1,
                        Published::StorageFull => full += 1,
                        Published::RateLimited(_) => {}
                        other => panic!("{other:?}"),
                    }
                }
                (accepted, full)
            })
        })
        .collect();
    let mut sum = (0, 0);
    for task in tasks {
        let (accepted, full) = task.await.unwrap();
        sum = (sum.0 + accepted, sum.1 + full);
    }
    sum
}

/// A publish that waits too long for a lock is tried again, as the API's caller does after a `503`.
async fn publish_patiently(s: &dyn EventStore, e: &NewEvent, l: &EventLimits) -> Published {
    for _ in 0..20 {
        match s.publish(e, l).await {
            Ok(p) => return p,
            Err(e) => assert_lock_timeout(&e),
        }
    }
    panic!("no lock in 20 tries");
}

/// Only a wait for a lock may fail, never a deadlock (`40P01`).
fn assert_lock_timeout(e: &Error) {
    let Error::Database(sqlx::Error::Database(d)) = e else {
        panic!("{e:?}");
    };
    assert_eq!(d.code().as_deref(), Some("55P03"), "{d:?}");
}

async fn storage_cap(h: &Pair) {
    // Empty events (28 bytes sealed) with 20 subscribers: the rows count.
    let (t, u) = h.tenant().await;
    let apps: [NodeId; 21] = h.apps(t, u).await;
    h.subscribe(t, apps[0], &apps[1..], TOPIC).await;
    let cost = 28 + ROW_BYTES * 21;
    let l = EventLimits {
        tenant_bytes: 30 * cost + cost / 2,
        ..limits()
    };
    let shop = apps[0];
    let (accepted, full) = publish_many(h, 16, 4, &l, move |_| event(t, shop)).await;
    assert_eq!((accepted, full), (30, 34));
    let seen = h.seen(t).await;
    assert_eq!((seen.stored, seen.events), (30 * cost, 30));
    assert_eq!(
        seen.count(DeliveryState::Waiting),
        600,
        "nothing was dropped"
    );

    // Another tenant is not affected.
    let (t2, u2) = h.tenant().await;
    let [shop2, app2] = h.apps(t2, u2).await;
    h.subscribe(t2, shop2, &[app2], TOPIC).await;
    let p = h.a.publish(&event(t2, shop2), &l).await.unwrap();
    assert_eq!(subscribers(p), 1);

    // All tenants together are over the platform's cap: only the large one is held back.
    let l = EventLimits {
        platform_bytes: 30 * cost,
        ..limits()
    };
    let p = h.a.publish(&event(t, shop), &l).await.unwrap();
    assert_eq!(p, Published::StorageFull);
    let p = h.a.publish(&event(t2, shop2), &l).await.unwrap();
    assert_eq!(subscribers(p), 1);
}

async fn room(h: &Pair) {
    let (t, u) = h.tenant().await;
    let [shop, one] = h.apps(t, u).await;
    h.subscribe(t, shop, &[one], TOPIC).await;
    let big = |key: Option<u8>| NewEvent {
        content: vec![3; 10_000],
        key_hash: key.map(|k| [k; 32]),
        ..event(t, shop)
    };
    let cost = 10_000 + 2 * ROW_BYTES;
    let l = EventLimits {
        tenant_bytes: 3 * cost + ROW_BYTES,
        ..limits()
    };
    for key in [Some(1), None, None] {
        subscribers(h.a.publish(&big(key), &l).await.unwrap());
    }
    let first = h.once(Outcome::Delivered).await.0;
    h.once(failed("status")).await;
    assert_eq!(h.seen(t).await.stored, 3 * cost, "kept for replay");
    // The delivered event makes room, and its key still counts.
    subscribers(h.a.publish(&big(None), &l).await.unwrap());
    let seen = h.seen(t).await;
    assert_eq!((seen.events, seen.emptied), (3, 1));
    assert_eq!(seen.stored, 3 * cost + ROW_BYTES);
    let repeated = Published::Accepted {
        event: first_event(h, &big(Some(1)), &l).await,
        subscribers: 1,
        repeated: true,
    };
    let p = h.b.publish(&big(Some(1)), &l).await.unwrap();
    assert_eq!(p, repeated);
    // What waits, and what failed, never goes for room.
    let p = h.a.publish(&big(None), &l).await.unwrap();
    assert_eq!(p, Published::StorageFull);
    assert_eq!(h.seen(t).await, seen, "a refused event changes nothing");
    assert!(
        h.a.done(&first.lease, Outcome::Delivered)
            .await
            .unwrap()
            .is_none()
    );
}

async fn first_event(h: &Pair, e: &NewEvent, l: &EventLimits) -> Uuid {
    match h.a.publish(e, l).await.unwrap() {
        Published::Accepted {
            event,
            repeated: true,
            ..
        } => event,
        other => panic!("{other:?}"),
    }
}

async fn waiting_cap(h: &Pair) {
    let (t, u) = h.tenant().await;
    let [shop, slow, other] = h.apps(t, u).await;
    h.subscribe(t, shop, &[slow], "orders.*").await;
    let l = EventLimits {
        waiting: 25,
        ..limits()
    };
    let (accepted, _) = publish_many(h, 16, 3, &l, move |_| event(t, shop)).await;
    assert_eq!(accepted, 48, "the publisher goes on");
    let seen = h.seen(t).await;
    assert_eq!(seen.count(DeliveryState::Waiting), 25);
    let full = (DeliveryState::Dead, Some("backlog_full".to_owned()));
    assert_eq!(seen.deliveries.iter().filter(|d| **d == full).count(), 23);
    // The other receiver goes on, and a delivered event frees a place.
    h.subscribe(t, shop, &[other], TOPIC).await;
    subscribers(h.a.publish(&event(t, shop), &l).await.unwrap());
    assert_eq!(h.seen(t).await.count(DeliveryState::Waiting), 26);
    let claimed = h.claim(4).await;
    assert_eq!(claimed.len(), 2);
    for c in claimed {
        h.a.done(&c.lease, Outcome::Delivered).await.unwrap();
    }
    subscribers(h.a.publish(&event(t, shop), &l).await.unwrap());
    assert_eq!(h.seen(t).await.count(DeliveryState::Waiting), 26);
}

async fn leases(h: &Pair) {
    let (t, u) = h.tenant().await;
    let apps: [NodeId; 7] = h.apps(t, u).await;
    h.subscribe(t, apps[0], &apps[1..], TOPIC).await;
    let e = event(t, apps[0]);
    for e in [&e, &event(t, apps[0])] {
        assert_eq!(subscribers(h.a.publish(e, &limits()).await.unwrap()), 6);
    }
    // Many rounds at the same time: one for each subscription, four for the tenant.
    let tasks: Vec<_> = (0..12)
        .map(|i| {
            let s = if i % 2 == 0 { h.a.clone() } else { h.b.clone() };
            tokio::spawn(async move { s.claim(&round(4)).await.unwrap().0 })
        })
        .collect();
    let mut claimed = Vec::new();
    for task in tasks {
        claimed.extend(task.await.unwrap());
    }
    // A round that waited too long for the lock of the claims leaves some for the next.
    claimed.extend(h.claim(4).await);
    assert_eq!(claimed.len(), 4);
    let of = |c: &[Claimed]| c.iter().map(|c| c.app).collect::<HashSet<_>>();
    assert_eq!(of(&claimed).len(), 4);
    assert!(h.claim(4).await.is_empty());

    let c = &claimed[0];
    assert_eq!(
        (c.target, c.topic.as_str(), c.attempts),
        (apps[0], TOPIC, 0)
    );
    let held = h.b.held(&c.lease).await.unwrap().unwrap();
    let meta = HeldEvent {
        id: e.id,
        app: apps[0],
        topic: TOPIC.into(),
        scope: SCOPE.into(),
        published_at: held.event.as_ref().unwrap().published_at,
    };
    let want = Held {
        app: c.app,
        subscription: wanted("shop", TOPIC, apps[0], &[SCOPE]),
        active: true,
        attempts: 0,
        replay: false,
        started: false,
        expired: false,
        event: Some(meta),
        seq: None,
    };
    assert_eq!(held, want);
    let published = held.event.unwrap().published_at;
    assert!(published > crate::now() - Duration::from_secs(60));
    let Some(Item::Event(got)) = h.b.start(&c.lease, LONG).await.unwrap() else {
        panic!("no event");
    };
    assert!(h.a.held(&c.lease).await.unwrap().unwrap().started);
    assert_eq!(
        (got.id, &got.content),
        (e.id, &e.content),
        "the oldest first"
    );
    assert!(
        h.a.start(&c.lease, LONG).await.unwrap().is_none(),
        "once for each claim"
    );
    let (one, other) = (claimed[1].lease, claimed[2].lease);
    let stale = Lease {
        claim: Uuid::now_v7(),
        ..one
    };
    let mixed = Lease {
        subscription: other.subscription,
        ..one
    };
    for wrong in [stale, mixed] {
        assert!(h.a.held(&wrong).await.unwrap().is_none());
        assert!(h.a.start(&wrong, LONG).await.unwrap().is_none());
        let done = h.a.done(&wrong, Outcome::Delivered).await.unwrap();
        assert!(done.is_none());
    }
    let done = h.a.done(&c.lease, Outcome::Delivered).await.unwrap();
    let want = Done {
        state: DeliveryState::Delivered,
        more: true,
        paused: false,
    };
    assert_eq!(done, Some(want));
    let done = h.a.done(&c.lease, Outcome::Delivered).await.unwrap();
    assert!(done.is_none(), "a repeated answer changes nothing");
    assert!(h.a.held(&c.lease).await.unwrap().is_none(), "it is over");

    // A late answer counts while no round of claims has ended the lease.
    h.b.start(&claimed[3].lease, LONG).await.unwrap().unwrap();
    // The leases run out: one that never started goes back as it was, a started one failed.
    h.b.start(&claimed[1].lease, LONG).await.unwrap().unwrap();
    h.age(LONG + Duration::from_secs(1)).await;
    let late = h.a.start(&claimed[2].lease, LONG).await.unwrap();
    assert!(late.is_none(), "too late to start");
    assert!(h.a.held(&claimed[2].lease).await.unwrap().unwrap().expired);
    let done = h.a.done(&claimed[3].lease, Outcome::Delivered).await;
    assert_eq!(done.unwrap().unwrap().state, DeliveryState::Delivered);
    assert_eq!(h.claim(6).await.len(), 6);
    let done = h.a.done(&claimed[2].lease, Outcome::Delivered).await;
    assert!(done.unwrap().is_none(), "a late answer after a new lease");
    let waiting = h.seen(t).await;
    let ran_out = Some("lease_ran_out".to_owned());
    let n = waiting.deliveries.iter().filter(|d| d.1 == ran_out).count();
    assert_eq!(n, 1);
}

async fn turns(h: &Pair) {
    // Tenant one has many due subscriptions, the others one each: nobody waits for the first.
    let mut tenants = Vec::new();
    for n in [5, 1, 1] {
        let (t, u) = h.tenant().await;
        let apps: [NodeId; 6] = h.apps(t, u).await;
        h.subscribe(t, apps[0], &apps[1..=n], TOPIC).await;
        h.a.publish(&event(t, apps[0]), &limits()).await.unwrap();
        tenants.push(t);
    }
    let mut r = ClaimRound {
        limit: 2,
        ..round(4)
    };
    let (mut seen, mut firsts) = (Vec::new(), HashSet::new());
    for _ in 0..4 {
        let (claimed, next) = h.a.claim(&r).await.unwrap();
        r.after = next;
        let mine = claimed.iter().map(|c| c.lease.tenant);
        seen.extend(mine.filter(|t| tenants.contains(t)));
        if seen.len() <= 4 {
            firsts.extend(seen.iter().copied());
        }
    }
    assert_eq!(firsts.len(), 3, "each tenant in the first two rounds");
}

async fn failures_and_pause(h: &Pair) {
    let (t, u) = h.tenant().await;
    let [shop, app] = h.apps(t, u).await;
    h.subscribe(t, shop, &[app], TOPIC).await;
    let bad = event(t, shop);
    h.a.publish(&bad, &limits()).await.unwrap();
    // One bad event alone: ten tries, no pause, a dead letter.
    for n in 1..=MAX_ATTEMPTS {
        let (c, done) = h.once(failed("status")).await;
        assert_eq!((c.attempts, c.trial, done.paused), (n - 1, false, false));
        assert!(h.claim(4).await.is_empty(), "it waits for its next try");
        let dead = done.state == DeliveryState::Dead;
        assert_eq!(dead, n == MAX_ATTEMPTS);
        h.age(DAY / 2 + DAY / 8).await;
    }
    let dead = (DeliveryState::Dead, Some("status".to_owned()));
    assert_eq!(h.seen(t).await.deliveries, [dead]);

    // Five different events pause it. The old failures were of one event, so four more do.
    for n in 1..=6 {
        h.a.publish(&event(t, shop), &limits()).await.unwrap();
        if n <= 4 {
            let (_, done) = h.once(failed("status")).await;
            assert_eq!(done.paused, n == 4);
        }
    }
    assert!(h.claim(4).await.is_empty(), "paused");
    h.age(FIRST_HOLD).await;
    // The trial takes an event that was never tried, and a failure counts no attempt.
    let (first, done) = h.once(failed("status")).await;
    assert!(first.trial && first.attempts == 0 && done.state == DeliveryState::Waiting);
    h.age(FIRST_HOLD).await;
    assert!(
        h.claim(4).await.is_empty(),
        "the next trial is a minute later"
    );
    h.age(FIRST_HOLD).await;
    let (second, _) = h.once(Outcome::NotReady { crashed: true }).await;
    assert!(second.trial && second.lease.delivery != first.lease.delivery);
    h.age(FIRST_HOLD).await;
    let (_, done) = h.once(Outcome::Delivered).await;
    assert!(done.more, "one success ends the pause");
    assert!(!h.claim(4).await[0].trial);
}

async fn other_outcomes(h: &Pair) {
    let (t, u) = h.tenant().await;
    let [shop, app] = h.apps(t, u).await;
    h.subscribe(t, shop, &[app], TOPIC).await;
    h.a.publish(&event(t, shop), &limits()).await.unwrap();
    let (_, done) = h.once(Outcome::NotReady { crashed: false }).await;
    assert_eq!((done.state, done.more), (DeliveryState::Waiting, false));
    h.age(FIRST_HOLD).await;
    let (_, done) = h.once(Outcome::GivenBack).await;
    assert_eq!((done.state, done.more), (DeliveryState::Waiting, true));
    let (c, done) = h.once(Outcome::SubscriptionEnded).await;
    assert_eq!((c.attempts, done.state), (0, DeliveryState::Dead));
    for _ in 0..2 {
        h.a.publish(&event(t, shop), &limits()).await.unwrap();
    }
    let (_, done) = h.once(Outcome::BeforeBinding).await;
    assert_eq!((done.state, done.more), (DeliveryState::Dropped, true));
    let (_, done) = h.once(Outcome::BeforeBinding).await;
    assert!(!done.more);
    h.a.publish(&event(t, shop), &limits()).await.unwrap();
    let (_, done) = h.once(Outcome::NotVisible).await;
    assert_eq!(done.state, DeliveryState::Dropped);
    h.a.clean(t, BATCH).await.unwrap();
    let ended = (DeliveryState::Dead, Some("subscription_ended".to_owned()));
    assert_eq!(h.seen(t).await.deliveries, [ended], "the dropped one goes");
}

async fn clean_up(h: &Pair) {
    let (t, u) = h.tenant().await;
    let [shop, app, gone] = h.apps(t, u).await;
    h.subscribe(t, shop, &[app, gone], TOPIC).await;
    let clean = async |limit: u32| {
        let mut n = 0;
        loop {
            let changed = h.b.clean(t, limit).await.unwrap();
            if changed == 0 {
                break;
            }
            n += 1;
            assert!(changed <= limit, "a step is small");
            assert!(n < 100, "the clean-up ends");
        }
        h.seen(t).await
    };
    for _ in 0..5 {
        h.a.publish(&event(t, shop), &limits()).await.unwrap();
    }
    h.age(DAY * 7 - Duration::from_secs(60)).await;
    let before = h.seen(t).await;
    assert_eq!(clean(2).await, before, "nothing that waits goes");
    // `app` got its events; those of `gone` wait, and its subscription ends.
    for _ in 0..5 {
        let c = h.claim(4).await.into_iter().find(|c| c.app == app).unwrap();
        h.a.done(&c.lease, Outcome::Delivered).await.unwrap();
        h.age(Duration::ZERO).await;
        let rest: Vec<_> = seen_leases(h, t).await;
        for lease in rest {
            h.a.done(&lease, Outcome::NotReady { crashed: false })
                .await
                .unwrap();
        }
    }
    h.a.set_subscriptions(t, gone, &[]).await.unwrap();
    h.age(Duration::from_secs(120)).await;
    // Seven days: what waited is a dead letter now, and its event stays with it.
    let seen = clean(2).await;
    let ended = (DeliveryState::Dead, Some("subscription_ended".to_owned()));
    assert_eq!(seen.deliveries.iter().filter(|d| **d == ended).count(), 5);
    assert_eq!((seen.events, seen.deliveries.len()), (5, 10));
    h.age(DAY * 14 + Duration::from_secs(1)).await;
    let seen = clean(2).await;
    let left = Seen {
        subscriptions: 1,
        ..Seen::default()
    };
    assert_eq!(seen, left, "only the active subscription is left");
    assert!(h.a.stored_tenants(None, 1000).await.unwrap().contains(&t));
    upkeep::clean_all(&*h.a, 2).await.unwrap();
}

/// The leases of the tenant that are held now, by a claim of all that is free and a look at the rows.
async fn seen_leases(h: &Pair, t: TenantId) -> Vec<Lease> {
    if let Some(m) = &h.memory {
        return m.0.leases(t);
    }
    let mut tx = system(h.pool.as_ref().unwrap()).await;
    let rows: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "select subscription_id, id, claim_id from app_event_deliveries \
         where tenant_id = $1 and state = 'leased'",
    )
    .bind(t)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    rows.into_iter()
        .map(|(subscription, delivery, claim)| Lease {
            tenant: t,
            subscription,
            delivery,
            claim,
        })
        .collect()
}

async fn purge(h: &Pair) {
    let (t, u) = h.tenant().await;
    let [shop, app, other] = h.apps(t, u).await;
    // `other` publishes to `app` and to itself; `shop` publishes to `app`.
    let both = [
        wanted("shop", TOPIC, shop, &[SCOPE]),
        wanted("other", TOPIC, other, &[SCOPE]),
    ];
    h.a.set_subscriptions(t, app, &both).await.unwrap();
    h.subscribe(t, other, &[other], TOPIC).await;
    for _ in 0..4 {
        for from in [shop, other] {
            h.a.publish(&event(t, from), &limits()).await.unwrap();
        }
    }
    let leased = h.claim(4).await;
    assert_eq!(leased.len(), 3);
    let purge = async |app| {
        loop {
            match h.b.purge_app(t, app, 2).await.unwrap() {
                0 => return h.seen(t).await,
                n => assert!(n <= 2, "a step is small"),
            }
        }
    };
    // The receiver: the events of `other` stay for the other subscription.
    let seen = purge(app).await;
    assert_eq!((seen.subscriptions, seen.deliveries.len()), (1, 4));
    assert_eq!(seen.events, 8, "the content belongs to the publishers");
    for l in leased.iter().filter(|l| l.app == app) {
        let done = h.a.done(&l.lease, Outcome::Delivered).await.unwrap();
        assert!(done.is_none());
    }
    // The publisher: its events go, and also the subscriptions to it.
    let seen = purge(shop).await;
    assert_eq!((seen.events, seen.deliveries.len()), (4, 4));
    assert_eq!(purge(other).await, Seen::default());
    if let Some(pool) = &h.pool {
        let store = crate::apps::store::postgres::PgAppStore::new(pool.clone());
        for app in [shop, app, other] {
            crate::apps::store::AppStore::remove_app(&store, t, app)
                .await
                .expect("nothing refers to the app any more");
        }
    }
    // What comes late finds no app.
    let p = h.a.publish(&event(t, shop), &limits()).await.unwrap();
    assert_eq!(p, Published::NoApp);
    assert_eq!(h.a.set_subscriptions(t, app, &both).await.unwrap(), 0);
    let [new] = h.apps(t, u).await;
    assert_eq!(h.a.set_subscriptions(t, new, &both).await.unwrap(), 0);
    assert_eq!(h.seen(t).await, Seen::default());
}

async fn erasure(h: &Pair) {
    let (t, u) = h.tenant().await;
    let [shop, app] = h.apps(t, u).await;
    h.subscribe(t, shop, &[app], TOPIC).await;
    let (gone, stays) = (UserId::new(), UserId::new());
    let by = |user| NewEvent {
        on_behalf_of: Some(user),
        ..event(t, shop)
    };
    for user in [gone, stays, gone, gone] {
        h.a.publish(&by(user), &limits()).await.unwrap();
    }
    assert_eq!(h.b.erase_person(t, gone, 2).await.unwrap(), 2);
    assert_eq!(h.b.erase_person(t, gone, 2).await.unwrap(), 1);
    assert_eq!(h.seen(t).await.people, [stays]);
    // An event of the person that comes after the pass does not bring the ID back.
    h.a.publish(&by(gone), &limits()).await.unwrap();
    assert_eq!(h.seen(t).await.people, [stays]);
    h.age(ERASED_KEPT + Duration::from_secs(1)).await;
    h.a.erase_pending(10).await.unwrap();
    h.a.publish(&by(gone), &limits()).await.unwrap();
    assert_eq!(h.seen(t).await.people.len(), 2, "the mark is gone");
}

/// 1,100 settled events of `bytes` whose receiver is gone, and a new receiver. One publish looks at
/// 1,000 of them. Also the first event.
async fn many_settled(h: &Pair, bytes: usize, keys: bool) -> (TenantId, NodeId, NewEvent) {
    let (t, u) = h.tenant().await;
    let [shop, gone, next] = h.apps(t, u).await;
    h.subscribe(t, shop, &[gone], TOPIC).await;
    let make = || NewEvent {
        content: vec![7; bytes],
        key_hash: keys.then(rand::random),
        ..event(t, shop)
    };
    let first = make();
    subscribers(h.a.publish(&first, &limits()).await.unwrap());
    for _ in 1..1_100 {
        subscribers(h.a.publish(&make(), &limits()).await.unwrap());
    }
    while h.a.purge_app(t, gone, BATCH).await.unwrap() > 0 {}
    h.subscribe(t, shop, &[next], TOPIC).await;
    (t, shop, first)
}

/// The cap falls far below what is stored (a smaller plan): events go on, and the storage comes down.
async fn a_fallen_cap(h: &Pair) {
    let (t, shop, _) = many_settled(h, 28, false).await;
    let (old, cost) = (28 + ROW_BYTES, 28 + 2 * ROW_BYTES);
    assert_eq!(h.seen(t).await.stored, 1_100 * old);
    let l = EventLimits {
        tenant_bytes: 3 * cost,
        ..limits()
    };
    for (left, new) in [(100, 1), (1, 2), (0, 3)] {
        subscribers(h.a.publish(&event(t, shop), &l).await.unwrap());
        let seen = h.seen(t).await;
        assert_eq!(seen.stored, left * old + new * cost);
        assert_eq!(seen.count(DeliveryState::Waiting) as i64, new);
    }
    let seen = h.seen(t).await;
    let p = h.a.publish(&event(t, shop), &l).await.unwrap();
    assert_eq!(p, Published::StorageFull, "only waiting events are left");
    assert_eq!(h.seen(t).await, seen);
}

/// The cap falls below what waits: an event still takes the place of a settled one of its size.
async fn a_fallen_cap_below_what_waits(h: &Pair) {
    let (t, u) = h.tenant().await;
    let [shop, one] = h.apps(t, u).await;
    h.subscribe(t, shop, &[one], TOPIC).await;
    let of = |bytes: usize| NewEvent {
        content: vec![3; bytes],
        ..event(t, shop)
    };
    let cost = 10_000 + 2 * ROW_BYTES;
    let l = EventLimits {
        tenant_bytes: cost,
        ..limits()
    };
    for _ in 0..3 {
        subscribers(h.a.publish(&of(10_000), &limits()).await.unwrap());
    }
    h.once(Outcome::Delivered).await;
    subscribers(h.a.publish(&of(10_000), &l).await.unwrap());
    let seen = h.seen(t).await;
    assert_eq!((seen.events, seen.stored), (3, 3 * cost));
    assert_eq!(seen.count(DeliveryState::Waiting), 3);
    // A larger one would add to a storage that is above its cap.
    h.once(Outcome::Delivered).await;
    let seen = h.seen(t).await;
    let p = h.a.publish(&of(10_001), &l).await.unwrap();
    assert_eq!(p, Published::StorageFull);
    assert_eq!(h.seen(t).await, seen, "a refused event changes nothing");
}

/// Old events that free little each make room for a large one in steps, and no step is lost.
async fn room_in_steps(h: &Pair) {
    let (t, shop, first) = many_settled(h, 100, true).await;
    let stored = 1_100 * (100 + ROW_BYTES);
    let l = EventLimits {
        tenant_bytes: stored,
        ..limits()
    };
    let large = NewEvent {
        content: vec![7; 100_000],
        ..event(t, shop)
    };
    let p = h.a.publish(&large, &l).await.unwrap();
    assert_eq!(p, Published::MakingRoom);
    let seen = h.seen(t).await;
    assert_eq!((seen.events, seen.emptied), (100, 1_000));
    assert_eq!(seen.stored, stored - 100_000);
    subscribers(h.b.publish(&large, &l).await.unwrap());
    let seen = h.seen(t).await;
    assert_eq!((seen.events, seen.emptied), (90, 1_011));
    assert!(seen.stored <= stored);
    assert_eq!(first_event(h, &first, &l).await, first.id, "its key counts");
}

/// A refused event leaves the key of an event that is older than a day.
async fn a_refused_event_keeps_an_old_key(h: &Pair) {
    let (t, u) = h.tenant().await;
    let [shop, one] = h.apps(t, u).await;
    h.subscribe(t, shop, &[one], TOPIC).await;
    let with_key = || NewEvent {
        key_hash: Some([4; 32]),
        ..event(t, shop)
    };
    let full = EventLimits {
        tenant_bytes: 28 + 2 * ROW_BYTES,
        ..limits()
    };
    subscribers(h.a.publish(&with_key(), &full).await.unwrap());
    h.age(DAY + Duration::from_secs(1)).await;
    let seen = h.seen(t).await;
    assert_eq!(seen.keys, 1);
    let p = h.a.publish(&with_key(), &full).await.unwrap();
    assert_eq!(p, Published::StorageFull);
    assert_eq!(h.seen(t).await, seen);
    subscribers(h.a.publish(&with_key(), &limits()).await.unwrap());
    let seen = h.seen(t).await;
    assert_eq!((seen.events, seen.keys), (2, 1), "the key moved");
}

/// One event goes to 50 subscriptions and not to more: with one more nobody gets it.
async fn fan_out(h: &Pair) {
    let (t, u) = h.tenant().await;
    let apps: [NodeId; 6] = h.apps(t, u).await;
    let l = EventLimits {
        fanout: 4,
        ..limits()
    };
    h.subscribe(t, apps[0], &apps[1..5], TOPIC).await;
    assert_eq!(
        subscribers(h.a.publish(&event(t, apps[0]), &l).await.unwrap()),
        4
    );
    h.subscribe(t, apps[0], &apps[5..], "orders.*").await;
    let seen = h.seen(t).await;
    let p = h.a.publish(&event(t, apps[0]), &l).await.unwrap();
    assert_eq!(p, Published::TooManySubscribers);
    assert_eq!(h.seen(t).await, seen, "a refused event changes nothing");
    assert_eq!(EventLimits::of(Plan::Team).fanout, 50);
}

/// Only a stored event of a person is in the audit log, once, and without the content.
async fn audit(h: &Pair) {
    let (t, u) = h.tenant().await;
    let [shop, alone, app] = h.apps(t, u).await;
    h.subscribe(t, shop, &[app], TOPIC).await;
    let of_person = NewEvent {
        on_behalf_of: Some(u),
        key_hash: Some([7; 32]),
        content: b"marker-in-content-1234567890".to_vec(),
        ..event(t, shop)
    };
    subscribers(h.a.publish(&event(t, shop), &limits()).await.unwrap());
    subscribers(h.a.publish(&of_person, &limits()).await.unwrap());
    // The same key again, refused, and without a subscriber.
    let again = NewEvent {
        id: Uuid::now_v7(),
        ..of_person.clone()
    };
    assert_eq!(first_event(h, &again, &limits()).await, of_person.id);
    let other = NewEvent {
        content_hash: [2; 32],
        ..again.clone()
    };
    let p = h.a.publish(&other, &limits()).await.unwrap();
    assert_eq!(p, Published::KeyReused);
    let unheard = NewEvent {
        app: alone,
        ..again
    };
    let p = h.a.publish(&unheard, &limits()).await.unwrap();
    assert_eq!(subscribers(p), 0);

    let entries = h.audited(t).await;
    assert_eq!(entries.len(), 1);
    let e = &entries[0];
    assert_eq!(e.actor.actor.kind, PrincipalKind::App);
    assert_eq!(
        (e.actor.actor.id.0, e.actor.on_behalf_of),
        (shop.0, Some(u))
    );
    assert_eq!(e.target_id, Some(shop.to_string()));
    let data = serde_json::json!({ "event": of_person.id, "topic": TOPIC, "subscribers": 1 });
    assert_eq!(e.data, data);

    // After the erasure neither the event nor the entry names the person.
    h.a.erase_person(t, u, BATCH).await.unwrap();
    let late = NewEvent {
        id: Uuid::now_v7(),
        key_hash: None,
        ..of_person
    };
    subscribers(h.a.publish(&late, &limits()).await.unwrap());
    let entries = h.audited(t).await;
    let late: Vec<_> = entries
        .iter()
        .filter(|e| e.actor.on_behalf_of.is_none())
        .collect();
    assert_eq!((entries.len(), late.len()), (2, 1));
    assert!(h.seen(t).await.people.is_empty());
}

/// While the store makes room the publish goes on by itself, but not without an end.
async fn room_is_made_in_one_publish(h: &Pair) {
    let (t, shop, _) = many_settled(h, 100, true).await;
    let events = sealed(h.a.clone(), h.pool.as_ref());
    let l = EventLimits {
        tenant_bytes: 1_100 * (100 + ROW_BYTES),
        ..limits()
    };
    let content = format!("{{\"x\":\"{}\"}}", "y".repeat(100_000));
    let plain = PlainEvent {
        tenant: t,
        app: shop,
        topic: TOPIC,
        scope: SCOPE,
        content: content.as_bytes(),
        idempotency_key: None,
        on_behalf_of: None,
        trace: None,
    };
    // `room_in_steps` shows that one call of the store is not enough.
    assert_eq!(subscribers(events.publish(plain, &l).await.unwrap()), 1);
}

/// A round that had no time for the rest: the next one starts there, and never skips a tenant.
#[test]
fn a_round_that_was_cut_goes_on_after_the_last_tenant_that_had_its_turn() {
    let mut t = [(); 3].map(|()| TenantId::new());
    t.sort();
    let sub = Uuid::now_v7();
    let due: Vec<_> = [t[0], t[1], t[2], t[0], t[1]].map(|t| (t, sub)).into();
    let end = Some(t[2]);
    for (i, want) in [(1, Some(t[0])), (2, Some(t[1])), (3, end), (4, end)] {
        assert_eq!(cut_at(&due, i, end), want, "{i}");
    }
}

/// The cases whose claims must find nothing of another case, so each gets rows of its own.
macro_rules! suite {
    ($($case:ident),*) => {
        mod memory_store {
            $(#[tokio::test(flavor = "multi_thread")]
            async fn $case() {
                super::$case(&super::memory()).await;
            })*
        }
        mod postgres_store {
            $(#[sqlx::test(migrations = "../../migrations")]
            async fn $case(pool: sqlx::PgPool) {
                super::$case(&super::postgres(&pool)).await;
            })*
        }
    };
}
suite!(
    matching_and_subscriptions,
    bindings_that_end_or_lose_a_scope,
    lost_scopes_in_steps,
    idempotency,
    rates,
    storage_cap,
    room,
    waiting_cap,
    leases,
    turns,
    failures_and_pause,
    other_outcomes,
    clean_up,
    purge,
    erasure,
    a_fallen_cap,
    a_fallen_cap_below_what_waits,
    room_in_steps,
    a_refused_event_keeps_an_old_key,
    fan_out,
    audit,
    room_is_made_in_one_publish,
    lists,
    redelivery,
    redelivery_has_bounds,
    the_binding_bounds_what_is_sent_again,
    redelivery_counts_like_new_events,
    replays,
    a_replay_starts_with_the_subscription,
    a_replay_counts_like_new_events,
    discards,
    one_call_has_a_bound,
    a_place_is_taken_once,
    an_empty_step_stores_nothing,
    a_full_subscription_waits_in_the_journal,
    the_rest_of_the_storage_stays_for_apps,
    places_are_sent_again,
    targets
);
use nodes::{
    a_full_subscription_waits_in_the_journal, a_place_is_taken_once, an_empty_step_stores_nothing,
    places_are_sent_again, targets, the_rest_of_the_storage_stays_for_apps,
};
use resend::{
    a_replay_counts_like_new_events, a_replay_starts_with_the_subscription, discards, lists,
    one_call_has_a_bound, redelivery, redelivery_counts_like_new_events, redelivery_has_bounds,
    replays, the_binding_bounds_what_is_sent_again,
};

// ------------------------------------------------------------------------------- only Postgres

fn sealed(store: Arc<dyn EventStore>, pool: Option<&sqlx::PgPool>) -> AppEvents {
    let kek = Arc::new(LocalKekWrapper::from_bytes(&[5; 32]));
    let keys = match pool {
        Some(pool) => TenantKeys::new(Arc::new(PgTenantKeyStore::new(pool.clone())), kek),
        None => TenantKeys::new(Arc::new(MemoryTenantKeyStore::new()), kek),
    };
    AppEvents::new(store, Arc::new(keys))
}

/// The content and the idempotency key are nowhere in the tables, not in clear text and not as a
/// plain hash; the content opens only as the event it belongs to.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_dump_shows_no_content(pool: sqlx::PgPool) {
    use sha2::Digest;
    let h = postgres(&pool);
    let (t, u) = h.tenant().await;
    let [shop, app] = h.apps(t, u).await;
    h.subscribe(t, shop, &[app], TOPIC).await;
    let events = sealed(h.a.clone(), Some(&pool));
    let (content, key) = (&b"{\"note\":\"marker-in-content\"}"[..], "marker-in-key");
    let plain = PlainEvent {
        tenant: t,
        app: shop,
        topic: TOPIC,
        scope: SCOPE,
        content,
        idempotency_key: Some(key),
        on_behalf_of: None,
        trace: Some("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"),
    };
    subscribers(events.publish(plain, &limits()).await.unwrap());
    let again = events.publish(plain, &limits()).await.unwrap();
    assert!(matches!(again, Published::Accepted { repeated: true, .. }));
    let other = PlainEvent {
        content: b"{}",
        ..plain
    };
    let p = events.publish(other, &limits()).await.unwrap();
    assert_eq!(p, Published::KeyReused);
    let large = vec![b'x'; MAX_CONTENT + 1];
    let too_large = PlainEvent {
        content: &large,
        idempotency_key: None,
        ..plain
    };
    let e = events.publish(too_large, &limits()).await.unwrap_err();
    assert!(matches!(e, Error::Api(e) if e.code == ErrorCode::PayloadTooLarge));
    let largest = PlainEvent {
        content: &large[1..],
        ..too_large
    };
    subscribers(events.publish(largest, &limits()).await.unwrap());

    let mut tx = system(&pool).await;
    let hash = |b: &[u8]| hex::encode(sha2::Sha256::digest(b));
    for table in TABLES.iter().chain(&["tenant_keys"]) {
        for word in [
            "marker-in-content".to_owned(),
            "marker-in-key".to_owned(),
            hex::encode("marker-in-content"),
            hex::encode("marker-in-key"),
            hash(content),
            hash(key.as_bytes()),
        ] {
            let sql = format!("select count(*) from {table} r where strpos(r::text, $1) > 0");
            let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(&word)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            assert_eq!(n, 0, "{table} shows {word}");
        }
    }
    drop(tx);

    let claimed = h.claim(4).await.remove(0);
    let Some(Item::Event(mut got)) = h.a.start(&claimed.lease, LONG).await.unwrap() else {
        panic!("no event");
    };
    assert_eq!(events.open(t, &got).await.unwrap(), content);
    let (foreign, _) = h.tenant().await;
    assert!(events.open(foreign, &got).await.is_err(), "another tenant");
    got.id = Uuid::now_v7();
    let e = events.open(t, &got).await.unwrap_err();
    assert!(!format!("{e:?}").contains("marker"));
}

/// What was accepted is there, also when the server stops right after the answer: its connections are
/// cut at that moment, so whatever it had not committed is lost.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_an_accepted_event_outlives_its_server(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let (t, u) = h.tenant().await;
    let [shop, one, two] = h.apps(t, u).await;
    h.subscribe(t, shop, &[one, two], TOPIC).await;
    let options = pool
        .connect_options()
        .as_ref()
        .clone()
        .application_name("evt-killed");
    for n in 1..=20 {
        let server = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect_with(options.clone())
            .await
            .unwrap();
        let store = PgEventStore::new(server);
        let e = NewEvent {
            on_behalf_of: Some(u),
            ..event(t, shop)
        };
        let p = store.publish(&e, &limits()).await.unwrap();
        let cut: i64 = sqlx::query_scalar(
            "select count(*) filter (where pg_terminate_backend(pid)) from pg_stat_activity \
             where application_name = 'evt-killed' and datname = current_database()",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(cut > 0, "nothing was cut");
        assert_eq!(subscribers(p), 2);
        let seen = h.seen(t).await;
        assert_eq!((seen.events, seen.deliveries.len()), (n, 2 * n));
        assert_eq!(h.audited(t).await.len(), n);
    }
}

/// Publish, claim, start, done, clean-up, erasure, purge, redelivery, replay and discard at the same time: never a deadlock, and
/// every kept count is right at the end.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_all_at_once_never_deadlocks(pool: sqlx::PgPool) {
    let h = Arc::new(postgres(&pool));
    let (t, u) = h.tenant().await;
    let apps: [NodeId; 9] = h.apps(t, u).await;
    let person = UserId::new();
    // Every app listens to the first two.
    let all = [
        wanted("a", TOPIC, apps[0], &[SCOPE]),
        wanted("b", "orders.*", apps[1], &[SCOPE]),
    ];
    for app in &apps {
        h.a.set_subscriptions(t, *app, &all).await.unwrap();
    }
    // The usage row is there from the start, so `age` always waits for it first.
    let mut tx = system(&pool).await;
    sqlx::query("insert into app_event_usage (tenant_id) values ($1)")
        .bind(t)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let l = EventLimits {
        tenant_bytes: 400_000,
        ..limits()
    };
    let end = std::time::Instant::now() + Duration::from_secs(12);
    let mut tasks = Vec::new();
    for i in 0..20usize {
        let (h, l, all) = (h.clone(), l.clone(), all.clone());
        tasks.push(tokio::spawn(async move {
            let s = if i % 2 == 0 { h.a.clone() } else { h.b.clone() };
            let mut done = 0usize;
            let mut n = i;
            while std::time::Instant::now() < end {
                n += 1;
                let r = match i {
                    0..6 => {
                        let e = NewEvent {
                            on_behalf_of: Some(person),
                            ..event(t, apps[i % 2])
                        };
                        s.publish(&e, &l).await.map(|_| ())
                    }
                    6..14 => match s.claim(&round(8)).await {
                        Err(e) => Err(e),
                        Ok((claimed, _)) => {
                            let mut r = Ok(());
                            for c in claimed {
                                let outcome = match n % 5 {
                                    0 => failed("status"),
                                    1 => Outcome::NotVisible,
                                    _ => Outcome::Delivered,
                                };
                                r = r.and(s.start(&c.lease, LONG).await.map(|_| ()));
                                r = r.and(s.done(&c.lease, outcome).await.map(|_| ()));
                            }
                            r
                        }
                    },
                    14 => s.clean(t, 50).await.map(|_| ()),
                    15 => s.erase_person(t, person, 20).await.map(|_| ()),
                    16 => {
                        // An app is purged and comes back, over and over.
                        let app = apps[2 + n % 7];
                        let purged = s.purge_app(t, app, 20).await.map(|_| ());
                        purged.and(s.set_subscriptions(t, app, &all).await.map(|_| ()))
                    }
                    18.. => everything_again(&*s, t, apps[n % 9], n, &l).await,
                    _ => {
                        h.age(Duration::from_secs(30)).await;
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        Ok(())
                    }
                };
                match r {
                    Ok(()) => done += 1,
                    Err(e) => assert_lock_timeout(&e),
                }
            }
            done
        }));
    }
    for (i, task) in tasks.into_iter().enumerate() {
        assert!(task.await.unwrap() > 0, "task {i} did nothing");
    }
    h.seen(t).await;
}

/// The lists of an app, then one action on each of its subscriptions.
async fn everything_again(
    s: &dyn EventStore,
    t: TenantId,
    app: NodeId,
    n: usize,
    l: &EventLimits,
) -> Result<()> {
    use super::resend::{Action, Letters};
    let ctx = Context {
        tenant: t,
        actor: By::user(UserId::new()),
        scope: None,
        idempotency_key: None,
    };
    let page = PageRequest::default;
    for sub in s.list_subscriptions(t, app, page()).await?.items {
        s.list_deliveries(t, app, sub.id, None, page()).await?;
        let action = match n % 7 {
            0 => Action::Discard(Letters::All),
            1..4 => Action::Redeliver(Letters::All),
            _ => Action::Replay {
                from: crate::now() - DAY,
                to: crate::now(),
                dry_run: n % 7 == 6,
            },
        };
        s.act(&ctx, app, sub.id, &action, &[], l).await?;
    }
    Ok(())
}

/// A removed member and a deleted account: the triggers leave a job, and the pass finds the events
/// of every tenant, also in small steps.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_triggers_erase_people(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let (home, user) = h.tenant().await;
    let mut tenants = Vec::new();
    for _ in 0..3 {
        let (t, u) = h.tenant().await;
        let [shop, app] = h.apps(t, u).await;
        h.subscribe(t, shop, &[app], TOPIC).await;
        tenants.push((t, shop));
    }
    let publish = async || {
        for (t, shop) in &tenants {
            let e = NewEvent {
                on_behalf_of: Some(user),
                ..event(*t, *shop)
            };
            h.a.publish(&e, &limits()).await.unwrap();
        }
    };
    let left = async || {
        let mut n = 0;
        for (t, _) in &tenants {
            n += h.seen(*t).await.people.len();
        }
        n
    };
    let run = async |sql: &'static str, t: TenantId| {
        let mut tx = system(&pool).await;
        let done = sqlx::query(sql).bind(t).bind(user).execute(&mut *tx).await;
        assert_eq!(done.unwrap().rows_affected(), 1);
        tx.commit().await.unwrap();
    };
    publish().await;
    let (first, _) = tenants[0];
    run(
        "insert into memberships (tenant_id, user_id, role, content_role, created_kind, created_by) \
         values ($1, $2, 'member', 'manage', 'user', $2)",
        first,
    )
    .await;
    assert!(!h.a.erase_pending(10).await.unwrap());
    assert_eq!(left().await, 3, "nobody left");
    run(
        "delete from memberships where tenant_id = $1 and user_id = $2",
        first,
    )
    .await;
    assert!(!h.a.erase_pending(10).await.unwrap());
    assert_eq!(left().await, 2, "only where the person was removed");
    run(
        "update users set deleted_at = now() where tenant_id = $1 and id = $2",
        home,
    )
    .await;
    // Four tenants, one in each step.
    let mut steps = 0;
    while h.b.erase_pending(1).await.unwrap() {
        steps += 1;
        assert!(steps < 20, "the pass ends");
    }
    assert!(steps >= 3);
    assert_eq!(left().await, 0);
    publish().await;
    assert_eq!(left().await, 0, "a late event does not bring the ID back");
    let mut tx = system(&pool).await;
    let jobs: i64 = sqlx::query_scalar("select count(*) from app_event_erasure_jobs")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(jobs, 0);
}

/// A publish with an old key does not hold that key's event while it waits for a subscription: the end
/// of a try holds the subscription and then needs the event.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_an_old_key_locks_its_event_last(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let (t, u) = h.tenant().await;
    let [shop, app] = h.apps(t, u).await;
    h.subscribe(t, shop, &[app], TOPIC).await;
    let e = NewEvent {
        key_hash: Some([4; 32]),
        ..event(t, shop)
    };
    h.a.publish(&e, &limits()).await.unwrap();
    h.age(DAY * 2).await;
    let mut done = system(&pool).await;
    sqlx::raw_sql(
        "set local lock_timeout = '300ms'; \
         select 1 from app_event_subscriptions for no key update",
    )
    .execute(&mut *done)
    .await
    .unwrap();
    let (store, again) = (
        h.b.clone(),
        NewEvent {
            id: Uuid::now_v7(),
            ..e.clone()
        },
    );
    let publish = tokio::spawn(async move { store.publish(&again, &limits()).await });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!publish.is_finished(), "it waits for the subscription");
    sqlx::query("update app_events set open = open where tenant_id = $1 and id = $2")
        .bind(t)
        .bind(e.id)
        .execute(&mut *done)
        .await
        .expect("nobody holds the event");
    done.commit().await.unwrap();
    assert_eq!(subscribers(publish.await.unwrap().unwrap()), 1);
    assert_eq!(h.seen(t).await.events, 2);
}

/// A place in the journal goes through the queue as an event does, and the clean-up removes it when it
/// was delivered seven days ago.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_place_in_the_journal_is_delivered_and_cleaned(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let (t, u) = h.tenant().await;
    let [folder, app] = h.apps(t, u).await;
    let node = WantedSubscription {
        binding: "files".into(),
        topic: "node.created".into(),
        source: EventSource::Node(folder),
    };
    h.a.set_subscriptions(t, app, &[node]).await.unwrap();
    let mut tx = system(&pool).await;
    sqlx::query(
        "with s as (update app_event_subscriptions set waiting = 2 where tenant_id = $1 returning id), \
              u as (insert into app_event_usage (tenant_id, stored_bytes) values ($1, 1024)) \
         insert into app_event_deliveries (tenant_id, id, subscription_id, seq, next_try, queued_at) \
         select $1, gen_random_uuid(), s.id, n, now(), now() from s, generate_series(7, 8) n",
    )
    .bind(t)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut places = Vec::new();
    for outcome in [Outcome::Delivered, Outcome::SubscriptionEnded] {
        let c = h.claim(4).await.remove(0);
        let Some(Item::Journal(seq)) = h.a.start(&c.lease, LONG).await.unwrap() else {
            panic!("no place");
        };
        places.push(seq);
        h.a.done(&c.lease, outcome).await.unwrap().unwrap();
    }
    places.sort();
    assert_eq!(places, [7, 8]);
    h.age(DAY * 7 - Duration::from_secs(60)).await;
    assert_eq!(h.a.clean(t, 10).await.unwrap(), 0);
    h.age(Duration::from_secs(120)).await;
    assert_eq!(h.a.clean(t, 10).await.unwrap(), 1);
    let seen = h.seen(t).await;
    assert_eq!(
        (seen.count(DeliveryState::Dead), seen.stored),
        (1, ROW_BYTES)
    );
    h.age(DAY * 7).await;
    assert_eq!(h.a.clean(t, 10).await.unwrap(), 1);
    assert_eq!(h.seen(t).await.stored, 0);
}

/// The claims of one tenant take turns: while one is open, another one leases nothing, because it could
/// not see the first one's lease and would go over the tenant's limit.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_claims_of_a_tenant_take_turns(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let (t, u) = h.tenant().await;
    let [shop, one, two] = h.apps(t, u).await;
    h.subscribe(t, shop, &[one, two], TOPIC).await;
    h.a.publish(&event(t, shop), &limits()).await.unwrap();
    let mut open = system(&pool).await;
    sqlx::query("select pg_advisory_xact_lock(hashtextextended('app-events:' || $1::text, 0))")
        .bind(t)
        .execute(&mut *open)
        .await
        .unwrap();
    assert!(h.claim(1).await.is_empty(), "it waits for its turn");
    open.commit().await.unwrap();
    assert_eq!(h.claim(1).await.len(), 1);
    assert!(h.claim(1).await.is_empty());
}

/// Two apps that listen to each other sync at the same time: each holds its own row `for no key update`
/// and takes `for key share` on the other one, which do not block each other.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_syncs_of_two_apps_do_not_wait_for_each_other(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let (t, u) = h.tenant().await;
    let [one, two] = h.apps(t, u).await;
    let mut sync = system(&pool).await;
    sqlx::query("select 1 from apps where tenant_id = $1 and node_id = $2 for no key update")
        .bind(t)
        .bind(two)
        .execute(&mut *sync)
        .await
        .unwrap();
    // The sync of `two` is open. A wait would end with an error after 900 ms.
    h.subscribe(t, two, &[one], TOPIC).await;
    sqlx::query("select 1 from apps where tenant_id = $1 and node_id = $2 for key share")
        .bind(t)
        .bind(one)
        .execute(&mut *sync)
        .await
        .unwrap();
    sync.commit().await.unwrap();
}

/// The jobs of erasure are done in the order that they came: many new ones do not hold up a deleted
/// account, and one that cannot go on does not hold up the others.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_erasures_take_turns(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let (t, u) = h.tenant().await;
    let [shop, app] = h.apps(t, u).await;
    h.subscribe(t, shop, &[app], TOPIC).await;
    let (stuck, next) = (UserId::new(), UserId::new());
    for user in [stuck, next] {
        let e = NewEvent {
            on_behalf_of: Some(user),
            ..event(t, shop)
        };
        h.a.publish(&e, &limits()).await.unwrap();
    }
    let mut tx = system(&pool).await;
    let job =
        "insert into app_event_erasure_jobs (tenant_id, user_id, all_tenants) values ($1, $2, $3)";
    let newer = (0..100).map(|_| (UserId::new(), false));
    for (user, all) in [(stuck, false), (next, true)].into_iter().chain(newer) {
        let done = sqlx::query(job).bind(t).bind(user).bind(all);
        done.execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
    // Somebody holds the event of the first person.
    let mut held = system(&pool).await;
    sqlx::query("select 1 from app_events where on_behalf_of = $1 for update")
        .bind(stuck)
        .execute(&mut *held)
        .await
        .unwrap();
    // One step for the first person, and the walk of the account over its tenant.
    assert!(h.a.erase_pending(3).await.unwrap());
    assert_eq!(h.seen(t).await.people, [stuck]);
    held.rollback().await.unwrap();
    // More than one page of jobs in one pass.
    h.a.erase_pending(300).await.unwrap();
    assert_eq!(h.seen(t).await.people, []);
    let mut tx = system(&pool).await;
    let jobs: i64 = sqlx::query_scalar("select count(*) from app_event_erasure_jobs")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(jobs, 0);
}

/// A job that comes while a pass runs waits for the next pass, and the pass says so.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_pass_tells_of_a_newer_erasure(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let (t, _) = h.tenant().await;
    let (first, newer) = (UserId::new(), UserId::new());
    // The erasure of the first person brings the job of the other one.
    let sql = format!(
        "create function newer_job() returns trigger language plpgsql as $$ begin \
             insert into app_event_erasure_jobs (tenant_id, user_id, all_tenants) \
                 values (new.tenant_id, '{newer}', false); return null; end; $$; \
         create trigger newer_job after insert on app_event_erased_people for each row \
             when (new.user_id = '{first}') execute function newer_job();"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&pool)
        .await
        .unwrap();
    let mut tx = system(&pool).await;
    sqlx::query(
        "insert into app_event_erasure_jobs (tenant_id, user_id, all_tenants) \
         values ($1, $2, false)",
    )
    .bind(t)
    .bind(first)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert!(h.a.erase_pending(300).await.unwrap(), "one is left");
    assert!(!h.a.erase_pending(300).await.unwrap(), "nothing is left");
}

/// Another server moved the job of a deleted account on since this one read it: neither a step nor the
/// end of the slower one changes the job.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_slower_server_never_moves_an_erasure_back(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let store = PgEventStore::new(pool.clone());
    let mut tenants = Vec::new();
    for _ in 0..3 {
        tenants.push(h.tenant().await.0);
    }
    tenants.sort();
    let (home, person) = (tenants[0], UserId::new());
    // Where the job is, and where the slower server read it: before a step, and before the end.
    for (now, read) in [(tenants[2], None), (tenants[1], Some(tenants[2]))] {
        let mut tx = system(&pool).await;
        let generation: i64 = sqlx::query_scalar(
            "insert into app_event_erasure_jobs (tenant_id, user_id, all_tenants, after_tenant) \
             values ($1, $2, true, $3) returning generation",
        )
        .bind(home)
        .bind(person)
        .bind(now)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let job = (home, person, true, read, generation);
        assert!(!store.erase_job(&job, &mut 100).await.unwrap());
        let mut tx = system(&pool).await;
        let jobs: Vec<Option<TenantId>> =
            sqlx::query_scalar("select after_tenant from app_event_erasure_jobs")
                .fetch_all(&mut *tx)
                .await
                .unwrap();
        assert_eq!(jobs, [Some(now)], "read at {read:?}");
        drop(tx);
        let job = (home, person, true, Some(now), generation);
        assert!(store.erase_job(&job, &mut 100).await.unwrap(), "the end");
    }
}

/// A note of an erased person that is renewed while the clean-up waits for it stays.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_renewed_erasure_is_kept(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let (t, _) = h.tenant().await;
    h.a.erase_person(t, UserId::new(), 1).await.unwrap();
    h.age(ERASED_KEPT + Duration::from_secs(1)).await;
    let mut look = pool.acquire().await.unwrap();
    let mut renewed = system(&pool).await;
    sqlx::query("update app_event_erased_people set erased_at = clock_timestamp()")
        .execute(&mut *renewed)
        .await
        .unwrap();
    // Longer than the look below may take.
    let store = PgEventStore::new(pool.clone()).with_timeouts(Duration::from_secs(120));
    let pass = tokio::spawn(async move { store.erase_pending(10).await });
    let end = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let waits: bool = sqlx::query_scalar(
            "select exists (select 1 from pg_stat_activity where datname = current_database() \
                 and wait_event_type = 'Lock' and query like 'delete from app_event_erased_people%')",
        )
        .fetch_one(&mut *look)
        .await
        .unwrap();
        if waits {
            break;
        }
        assert!(!pass.is_finished(), "the clean-up did not wait for the row");
        assert!(
            std::time::Instant::now() < end,
            "the clean-up never came to the row"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    renewed.commit().await.unwrap();
    pass.await.unwrap().unwrap();
    let mut tx = system(&pool).await;
    let kept: i64 = sqlx::query_scalar("select count(*) from app_event_erased_people")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(kept, 1, "the renewed note is gone");
}

/// A row that comes between the last step of the purge and the end of the app makes the end fail, so
/// the platform runs the purge again.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_late_event_stops_the_end_of_the_app(pool: sqlx::PgPool) {
    use crate::apps::provider::PurgeHook;
    use crate::apps::store::AppStore;
    let h = postgres(&pool);
    let (t, u) = h.tenant().await;
    let [shop, app] = h.apps(t, u).await;
    let hook = EventPurge(h.a.clone());
    let store = crate::apps::store::postgres::PgAppStore::new(pool.clone());
    for gone in [app, shop] {
        hook.app_purged(t, gone).await.unwrap();
        let subs = [wanted("s", TOPIC, shop, &[SCOPE])];
        if h.a.set_subscriptions(t, app, &subs).await.unwrap() == 1 {
            h.a.publish(&event(t, shop), &limits()).await.unwrap();
            assert!(store.remove_app(t, gone).await.is_err());
        }
        hook.app_purged(t, gone).await.unwrap();
        store.remove_app(t, gone).await.unwrap();
        let p = h.a.publish(&event(t, shop), &limits()).await.unwrap();
        assert_eq!(p == Published::NoApp, gone == shop);
    }
    assert_eq!(h.seen(t).await, Seen::default());
}

/// Fills every table with rows of a tenant. The tenant, its apps, a lease and the person.
async fn filled(h: &Pair) -> (TenantId, [NodeId; 2], Lease, UserId) {
    let (t, u) = h.tenant().await;
    let [shop, app] = h.apps(t, u).await;
    h.subscribe(t, shop, &[app], TOPIC).await;
    let person = UserId::new();
    for _ in 0..2 {
        let e = NewEvent {
            on_behalf_of: Some(person),
            key_hash: Some(rand::random()),
            ..event(t, shop)
        };
        h.a.publish(&e, &limits()).await.unwrap();
    }
    h.a.erase_person(t, UserId::new(), 1).await.unwrap();
    let mut tx = system(h.pool.as_ref().unwrap()).await;
    sqlx::query(
        "insert into app_event_erasure_jobs (tenant_id, user_id, all_tenants) values ($1, $2, false)",
    )
    .bind(t)
    .bind(UserId::new())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mine = h.claim(1).await.into_iter().find(|c| c.lease.tenant == t);
    (t, [shop, app], mine.unwrap().lease, person)
}

/// Every table has forced row-level security: a tenant sees and writes only its own rows.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_row_level_security_holds_each_table(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let (a, ..) = filled(&h).await;
    let (b, _) = h.tenant().await;
    let mut names: Vec<String> = sqlx::query_scalar(
        "select relname::text from pg_class where relkind = 'r' and relname ~ '^app_event'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    names.sort();
    let mut tables = TABLES;
    tables.sort();
    assert_eq!(names, tables, "a new table needs a place in this test");
    for table in TABLES {
        let count = format!("select count(*) from {table}");
        for (who, some) in [(Some(a), true), (Some(b), false), (None, false)] {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("select set_config('ruum.tenant_id', $1, true)")
                .bind(who.map(|t| t.0.to_string()).unwrap_or_default())
                .execute(&mut *tx)
                .await
                .unwrap();
            let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(count.clone()))
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            assert_eq!(n > 0, some, "{table}");
            if who == Some(a) {
                let steal = format!("update {table} set tenant_id = '{}'", b.0);
                let done = sqlx::query(sqlx::AssertSqlSafe(steal))
                    .execute(&mut *tx)
                    .await;
                assert!(done.is_err(), "{table}: a row for another tenant");
            }
        }
    }
}

/// Without row-level security only the tenant filters of the statements keep tenants apart: tenant B
/// uses all the IDs of tenant A and changes nothing.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_store_filters_by_tenant_without_rls(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let (a, [shop, app], lease, person) = filled(&h).await;
    let (b, _) = h.tenant().await;
    without_rls(&pool).await;
    let before = h.seen(a).await;
    assert_eq!((before.people.len(), before.subscriptions), (2, 1));
    let p = h.a.publish(&event(b, shop), &limits()).await.unwrap();
    assert_eq!(p, Published::NoApp);
    let folder = [WantedSubscription {
        binding: "files".into(),
        topic: "node.created".into(),
        source: EventSource::Node(shop),
    }];
    assert_eq!(h.a.set_subscriptions(b, app, &folder).await.unwrap(), 0);
    assert_eq!(h.a.keep_subscriptions(b, app, &[]).await.unwrap(), 0);
    let of = SubscriptionsOf::Receiver(app);
    assert_eq!(h.a.subscriptions(b, of).await.unwrap(), []);
    assert_eq!(h.a.subscribed_apps(b, None, 9).await.unwrap(), []);
    let foreign = Lease { tenant: b, ..lease };
    assert!(h.a.held(&foreign).await.unwrap().is_none());
    assert!(h.a.start(&foreign, LONG).await.unwrap().is_none());
    let done = h.a.done(&foreign, Outcome::Delivered).await.unwrap();
    assert!(done.is_none());
    let none = h.a.list_subscriptions(b, app, PageRequest::default()).await;
    assert!(none.unwrap().items.is_empty());
    let page = PageRequest::default();
    let none = h.a.list_deliveries(b, app, lease.subscription, None, page);
    assert!(none.await.unwrap().is_none());
    // Ruum's own events (card R-6e).
    assert_eq!(h.a.set_subscriptions(a, app, &folder).await.unwrap(), 1);
    let mut tx = system(&pool).await;
    let counted = "insert into journal_counters (tenant_id, last_seq) select unnest($1::uuid[]), 1 \
                   on conflict (tenant_id) do update set last_seq = journal_counters.last_seq + 1";
    sqlx::query(counted)
        .bind([a, b])
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mine = h.a.node_readers(a).await.unwrap().remove(0);
    let step = super::nodes::NodeStep {
        subscription: mine.subscription,
        from: mine.last_seq,
        to: mine.last_seq + 1,
        places: vec![mine.last_seq + 1],
    };
    assert_eq!(h.a.node_readers(b).await.unwrap(), []);
    assert!(!h.a.advance(b, &step, &limits()).await.unwrap());
    assert_eq!(h.a.node_subscriptions(b, shop).await.unwrap(), 0);
    let target = h.a.node_target(b, app, mine.subscription).await;
    assert_eq!(target.unwrap(), None);
    assert_eq!(h.a.node_readers(a).await.unwrap(), [mine]);
    let before = h.seen(a).await;
    assert_eq!(h.a.erase_person(b, person, 10).await.unwrap(), 0);
    assert_eq!(h.a.purge_app(b, app, 10).await.unwrap(), 0);
    assert_eq!(h.a.purge_app(b, shop, 10).await.unwrap(), 0);
    h.age(DAY * 30).await;
    assert_eq!(h.a.clean(b, 100).await.unwrap(), 0);
    assert_eq!(h.seen(a).await, before);
    // And A's own calls still work.
    assert!(h.a.clean(a, 100).await.unwrap() > 0);
    assert_eq!(h.a.erase_person(a, person, 10).await.unwrap(), 2);
}

/// The tables as their owner sees them when nobody forces row-level security.
async fn without_rls(pool: &sqlx::PgPool) {
    for table in TABLES.iter().chain(&["apps"]) {
        let sql = format!("alter table {table} no force row level security");
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(pool)
            .await
            .unwrap();
    }
}

/// All rows of the tenant in the tables of events.
async fn rows_of(pool: &sqlx::PgPool, t: TenantId) -> Vec<String> {
    let mut all = Vec::new();
    for table in TABLES {
        let sql = format!("select '{table} ' || r::text from {table} r where tenant_id = $1");
        let rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(t)
            .fetch_all(pool)
            .await
            .unwrap();
        assert!(!rows.is_empty(), "{table}");
        all.extend(rows);
    }
    all.sort();
    all
}

/// The strongest look at the tenant filters: tenant B is a copy of tenant A with the same IDs, there is
/// no row-level security, and nothing that B does may change or show a row of A.
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_a_twin_with_the_same_ids_touches_nothing(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let (a, u) = h.tenant().await;
    let [shop, app, slow] = h.apps(a, u).await;
    h.subscribe(a, shop, &[app, slow], TOPIC).await;
    let person = UserId::new();
    let keyed = NewEvent {
        on_behalf_of: Some(person),
        key_hash: Some([4; 32]),
        ..event(a, shop)
    };
    // Two events are delivered to both and settled (B's publish makes room with one, its clean-up
    // removes the other), one is dead for one, and some wait.
    h.a.publish(&keyed, &limits()).await.unwrap();
    for outcome in [
        Outcome::Delivered,
        Outcome::Delivered,
        Outcome::SubscriptionEnded,
    ] {
        let claimed = h.claim(4).await;
        assert_eq!(claimed.len(), 2);
        for c in claimed {
            let first = matches!(outcome, Outcome::Delivered) || c.app == app;
            let outcome = if first { outcome } else { Outcome::NotVisible };
            h.a.done(&c.lease, outcome).await.unwrap().unwrap();
        }
        let e = NewEvent {
            key_hash: None,
            id: Uuid::now_v7(),
            ..keyed.clone()
        };
        h.a.publish(&e, &limits()).await.unwrap();
    }
    h.age(DAY * 15).await;
    let e = NewEvent {
        key_hash: None,
        id: Uuid::now_v7(),
        ..keyed.clone()
    };
    h.a.publish(&e, &limits()).await.unwrap();
    h.a.erase_person(a, UserId::new(), 1).await.unwrap();
    let mut tx = system(&pool).await;
    sqlx::query("insert into app_event_erasure_jobs (tenant_id, user_id, all_tenants) values ($1, $2, false)")
        .bind(a)
        .bind(person)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let leases = h.claim(4).await;
    assert_eq!(leases.len(), 2);

    // The copy. An app of B with the ID of A's app has no node of its own.
    let (b, _) = h.tenant().await;
    without_rls(&pool).await;
    sqlx::query(
        "do $$ declare c record; begin \
           for c in select conname from pg_constraint \
               where conrelid = 'apps'::regclass and contype = 'f' loop \
               execute format('alter table apps drop constraint %I', c.conname); \
           end loop; end $$",
    )
    .execute(&pool)
    .await
    .unwrap();
    for table in ["apps"].iter().chain(&TABLES) {
        let columns: String = sqlx::query_scalar(
            "select string_agg(quote_ident(column_name), ', ') from information_schema.columns \
             where table_schema = 'public' and table_name = $1 and is_generated = 'NEVER'",
        )
        .bind(table)
        .fetch_one(&pool)
        .await
        .unwrap();
        let sql = format!(
            "insert into {table} ({columns}) select {columns} from (select (jsonb_populate_record( \
                 null::{table}, to_jsonb(r) || jsonb_build_object('tenant_id', $2::uuid) \
                     || case when '{table}' = 'apps' \
                        then jsonb_build_object('slug', 'twin-' || (to_jsonb(r) ->> 'slug')) \
                        else '{{}}' end)).* \
             from {table} r where tenant_id = $1) x"
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(a)
            .bind(b)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "update app_events set content = decode(repeat('08', 28), 'hex') where tenant_id = $1",
    )
    .bind(b)
    .execute(&pool)
    .await
    .unwrap();
    // The next failure of B's leased deliveries is the last one, not that of A's.
    sqlx::query(
        "update app_event_deliveries set attempts = 9 where tenant_id = $1 and state = 'leased'",
    )
    .bind(b)
    .execute(&pool)
    .await
    .unwrap();
    let twin = |i: usize| Lease {
        tenant: b,
        ..leases[i].lease
    };
    // Each join of the read names the tenant too: one row of B, and not the same one of A.
    // Without the filter both reads give the same delivery, whichever comes first.
    let attempts = async |l: &Lease| h.a.held(l).await.unwrap().unwrap().attempts;
    assert_eq!(attempts(&twin(0)).await, 9);
    assert_ne!(attempts(&leases[0].lease).await, 9);
    sqlx::query("update app_events set scope = 'twin.read' where tenant_id = $1")
        .bind(b)
        .execute(&pool)
        .await
        .unwrap();
    for _ in 0..2 {
        let held = h.a.held(&twin(0)).await.unwrap().unwrap();
        assert_eq!(held.event.unwrap().scope, "twin.read");
    }
    sqlx::query("update app_events set scope = $2 where tenant_id = $1")
        .bind(b)
        .bind(SCOPE)
        .execute(&pool)
        .await
        .unwrap();
    let before = rows_of(&pool, a).await;
    let same = async |step: &str| {
        assert!(rows_of(&pool, a).await == before, "{step} changed tenant A");
    };
    let Some(Item::Event(got)) = h.a.start(&twin(0), LONG).await.unwrap() else {
        panic!("no event");
    };
    assert_eq!(got.content, [8; 28], "the content of B");
    same("start").await;
    let done = h.a.done(&twin(0), failed("status")).await.unwrap();
    assert_eq!(done.unwrap().state, DeliveryState::Dead);
    same("done").await;
    sqlx::query(
        "update app_event_deliveries set lease_until = now() - interval '1 second' \
         where tenant_id = $1 and state = 'leased'",
    )
    .bind(b)
    .execute(&pool)
    .await
    .unwrap();
    // Only tenants after A: this round visits B.
    assert!(a < b);
    let r = ClaimRound {
        after: Some(a),
        ..round(4)
    };
    let claimed = h.a.claim(&r).await.unwrap().0;
    assert_eq!(claimed.len(), 2, "the lease that ran out ended");
    assert!(claimed.iter().all(|c| c.lease.tenant == b));
    same("claim").await;
    let done = h.a.done(&claimed[0].lease, Outcome::Delivered).await;
    assert_eq!(done.unwrap().unwrap().state, DeliveryState::Delivered);
    same("done of a delivered one").await;

    // A publish with the key of an old event that needs room.
    let stored = h.seen(b).await.stored;
    let l = EventLimits {
        tenant_bytes: stored,
        ..limits()
    };
    let e = NewEvent {
        tenant: b,
        id: Uuid::now_v7(),
        ..keyed.clone()
    };
    assert_eq!(subscribers(h.a.publish(&e, &l).await.unwrap()), 2);
    assert!(h.seen(b).await.stored <= stored);
    // The key is B's new event now; A's event with the key is the old one.
    let repeated = Published::Accepted {
        event: e.id,
        subscribers: 2,
        repeated: true,
    };
    assert_eq!(h.a.publish(&e, &l).await.unwrap(), repeated);
    same("publish").await;
    resend::of_a_twin(&h, &pool, a, b, app).await;
    same("the lists and actions of a person").await;
    // Every read of subscriptions is of one tenant.
    let mut both = vec![app, slow];
    both.sort();
    assert_eq!(h.a.subscribed_apps(b, None, 9).await.unwrap(), both);
    for (of, n) in [
        (SubscriptionsOf::Receiver(app), 1),
        (SubscriptionsOf::Publisher(shop), 2),
    ] {
        assert_eq!(h.a.subscriptions(b, of).await.unwrap().len(), n);
    }
    let held = [HeldBinding {
        name: "shop".into(),
        source: wanted("shop", TOPIC, shop, &["other"]).source,
    }];
    assert_eq!(h.a.keep_subscriptions(b, app, &held).await.unwrap(), 1);
    assert_eq!(h.a.keep_subscriptions(b, slow, &[]).await.unwrap(), 1);
    same("keep_subscriptions").await;
    // The first of a later window: nothing is counted for A.
    let subs = [wanted("shop", TOPIC, shop, &["other"])];
    assert_eq!(h.a.set_subscriptions(b, app, &subs).await.unwrap(), 1);
    let subs = [wanted("new", TOPIC, shop, &[SCOPE])];
    assert_eq!(h.a.set_subscriptions(b, app, &subs).await.unwrap(), 1);
    same("set_subscriptions").await;
    assert!(h.a.clean(b, 100).await.unwrap() > 0);
    while h.a.clean(b, 100).await.unwrap() > 0 {}
    same("clean").await;
    assert!(h.a.erase_person(b, person, 100).await.unwrap() > 0);
    same("erase_person").await;
    assert_eq!(h.seen(b).await.people, []);
    for gone in [slow, app, shop] {
        while h.a.purge_app(b, gone, 2).await.unwrap() > 0 {}
        same("purge_app").await;
    }
    assert_eq!(h.seen(b).await, Seen::default());
}

/// The measurement of card R-6b1: publish and claim with a million deliveries. Run by hand:
/// `cargo test --release -p ruum-core --lib million -- --ignored --nocapture`.
#[sqlx::test(migrations = "../../migrations")]
#[ignore = "a measurement; run it by hand"]
async fn postgres_measure_with_a_million_rows(pool: sqlx::PgPool) {
    let h = postgres(&pool);
    let store = PgEventStore::new(pool.clone());
    let mut tenants = Vec::new();
    for _ in 0..10 {
        let (t, u) = h.tenant().await;
        let apps: [NodeId; 21] = h.apps(t, u).await;
        h.subscribe(t, apps[0], &apps[1..], TOPIC).await;
        tenants.push((t, apps[0]));
    }
    let mut tx = system(&pool).await;
    // 100,000 deliveries of each tenant: 5,000 events of 1 KiB with 20 subscribers, half delivered.
    for sql in [
        "insert into app_events (tenant_id, id, source_app_id, topic, scope, content, bytes, \
                content_hash, subscribers, open, published_at) \
         select t.tenant_id, gen_random_uuid(), t.app, 'orders.created', 'orders.read', \
                decode(repeat('ab', 1024), 'hex'), 1024, decode(repeat('01', 32), 'hex'), 20, \
                case when i % 2 = 0 then 20 else 0 end, now() - i * interval '1 second' \
         from (select distinct tenant_id, target_app_id as app from app_event_subscriptions) t, \
              generate_series(1, 5000) i",
        "insert into app_event_deliveries (tenant_id, id, subscription_id, event_id, state, \
                next_try, queued_at, finished_at) \
         select e.tenant_id, gen_random_uuid(), s.id, e.id, \
                case when e.open > 0 then 'waiting' else 'delivered' end, e.published_at, \
                e.published_at, case when e.open = 0 then now() end \
         from app_events e join app_event_subscriptions s on s.tenant_id = e.tenant_id",
        "update app_event_subscriptions set waiting = 2500",
        "insert into app_event_usage (tenant_id, stored_bytes) \
         select tenant_id, sum(bytes + 512 * 21) from app_events group by tenant_id",
    ] {
        let start = std::time::Instant::now();
        let done = sqlx::query(sql).execute(&mut *tx).await.unwrap();
        println!(
            "filled {} rows in {:?}",
            done.rows_affected(),
            start.elapsed()
        );
    }
    tx.commit().await.unwrap();
    sqlx::query("vacuum analyze").execute(&pool).await.unwrap();
    let report = |what: &str, mut times: Vec<Duration>, all: Duration| {
        times.sort();
        let n = times.len();
        println!(
            "{what}: {n} calls, p50 {:?}, p99 {:?}, max {:?}, {:.0} a second",
            times[n / 2],
            times[n * 99 / 100],
            times[n - 1],
            n as f64 / all.as_secs_f64()
        );
    };
    let timed = async |what: &str, tasks: usize, cap: i64| {
        let l = EventLimits {
            tenant_bytes: cap,
            ..limits()
        };
        let start = std::time::Instant::now();
        let mut running = Vec::new();
        for i in 0..tasks {
            let (s, l, (t, shop)) = (h.a.clone(), l.clone(), tenants[i % tenants.len()]);
            running.push(tokio::spawn(async move {
                let mut times = Vec::new();
                for _ in 0..200 {
                    let e = NewEvent {
                        content: vec![7; 1024],
                        ..event(t, shop)
                    };
                    let one = std::time::Instant::now();
                    subscribers(s.publish(&e, &l).await.unwrap());
                    times.push(one.elapsed());
                }
                times
            }));
        }
        let mut times = Vec::new();
        for r in running {
            times.extend(r.await.unwrap());
        }
        report(what, times, start.elapsed());
    };
    timed("publish, 20 subscribers, 1 publisher", 1, i64::MAX).await;
    timed(
        "publish, 20 subscribers, 10 publishers of 10 tenants",
        10,
        i64::MAX,
    )
    .await;
    let stored = h.seen(tenants[0].0).await.stored;
    timed("publish that makes room, 1 publisher", 1, stored).await;

    let mut rounds = Vec::new();
    let (mut starts, mut dones) = (Vec::new(), Vec::new());
    let (mut claims, mut after) = (0, None);
    let begin = std::time::Instant::now();
    for _ in 0..100 {
        let r = ClaimRound { after, ..round(4) };
        let one = std::time::Instant::now();
        let (claimed, next) = store.claim(&r).await.unwrap();
        rounds.push(one.elapsed());
        (after, claims) = (next, claims + claimed.len());
        for c in claimed {
            let one = std::time::Instant::now();
            store.start(&c.lease, LONG).await.unwrap().unwrap();
            starts.push(one.elapsed());
            let one = std::time::Instant::now();
            store.done(&c.lease, Outcome::Delivered).await.unwrap();
            dones.push(one.elapsed());
        }
    }
    println!("claimed {claims} deliveries in 100 rounds");
    report("claim round (40 deliveries)", rounds, begin.elapsed());
    report("start", starts, begin.elapsed());
    report("done", dones, begin.elapsed());
    h.age(DAY * 8).await;
    let mut steps = Vec::new();
    let begin = std::time::Instant::now();
    for _ in 0..30 {
        let one = std::time::Instant::now();
        assert!(store.clean(tenants[1].0, BATCH).await.unwrap() > 0);
        steps.push(one.elapsed());
    }
    report("clean-up step (1,000 rows)", steps, begin.elapsed());
    let mut steps = Vec::new();
    let begin = std::time::Instant::now();
    while store
        .purge_app(tenants[2].0, tenants[2].1, BATCH)
        .await
        .unwrap()
        > 0
    {
        steps.push(begin.elapsed());
    }
    println!(
        "purge of the publisher: {} steps, {:?}",
        steps.len(),
        begin.elapsed()
    );
}
