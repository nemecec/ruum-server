//! Card R-6b3: `publishAppEvent` with the switch of events on, over HTTP through the runtime API and
//! the core with its stores in memory. The stores themselves have a conformance suite
//! (`ruum_core::apps::events`); with the switch off see `security.rs`.

use super::security::{agent_user_token, delegated, file, refused_with};
use super::support::*;
use ruum_core::NodeId;
use ruum_core::apps::events::{
    AppEvents, CLAIM_LEASE, ClaimRound, EventSource, Item, START_LEASE, StoredEvent,
    WantedSubscription,
};
use ruum_core::apps::store::Environment;
use ruum_core::apps::workload_tokens::principal_of;
use ruum_core::audit::{AuditEntry, AuditQuery};
use ruum_runtime_api::limits::Caps;
use ruum_testkit::gateway::token::decode_unverified;
use ruum_testkit::gateway::{Env, Req, Resp, RtApp, RuntimeApiWorld};
use serde_json::{Value, json};
use std::sync::{Mutex, Once};
use uuid::Uuid;

pub(super) const SHOP: &str = "apis:\n  orders:\n    visibility: internal\n    protocol: events\n    \
    spec: events.yaml\n    scopes: [\"read\", \"books\"]\n    topics:\n      \
    orders.created: { scope: read }\n      orders.closed: { scope: books }\n";
pub(super) const TRACE: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";

struct Shop {
    w: World,
    shop: RtApp,
    seed: AppSeed,
    token: String,
}

/// A world with events on and a live publisher that may act for a person.
async fn shop(caps: Option<Caps>) -> Shop {
    let w = World::with(Opts {
        events: true,
        caps,
        ..Opts::default()
    })
    .await
    .unwrap();
    let shop = w
        .seed_with("acme", "shop", &[file("doc", true)], SHOP)
        .await
        .unwrap();
    let seed = w.seed(&shop).unwrap();
    let token = w.workload_token(&shop, Env::Live).await.unwrap();
    let token = token.expose().to_owned();
    Shop {
        w,
        shop,
        seed,
        token,
    }
}

pub(super) fn post(topic: &str, token: &str, body: &str) -> Req {
    Req::post(INTERNAL_HOST, &format!("/v1/events/{topic}"))
        .header("Authorization", &format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(body.as_bytes().to_vec())
}

impl Shop {
    async fn send(&self, req: Req) -> Resp {
        self.w.send(req).await.unwrap()
    }

    /// An app that gets `topic` of the shop with the scope `read`.
    async fn receiver(&self, name: &str, topic: &str) -> NodeId {
        let app = self.w.seed_with("acme", name, &[], "").await.unwrap();
        let app = self.w.seed(&app).unwrap().app;
        let wanted = WantedSubscription {
            binding: "shop".into(),
            topic: topic.into(),
            source: EventSource::App {
                app: self.seed.app,
                api: "orders".into(),
                scopes: vec!["read".into()],
            },
        };
        let events = &self.w.state.services.apps.deps().events;
        let n = events
            .set_subscriptions(self.seed.tenant, app, &[wanted])
            .await
            .unwrap();
        assert_eq!(n, 1);
        app
    }

    /// The stored events that are due, one for each subscription, with their content.
    async fn due(&self) -> Vec<(StoredEvent, String)> {
        let s = &self.w.state.services;
        let store = s.apps.deps().events.clone();
        let round = ClaimRound {
            limit: 100,
            tenant_leases: 100,
            lease: CLAIM_LEASE,
            after: None,
        };
        let opener = AppEvents::new(store.clone(), s.tenant_keys.clone());
        let mut found = Vec::new();
        for c in store.claim(&round).await.unwrap().0 {
            let Some(Item::Event(e)) = store.start(&c.lease, START_LEASE).await.unwrap() else {
                panic!("no event");
            };
            let content = opener.open(self.seed.tenant, &e).await.unwrap();
            found.push((e, String::from_utf8(content).unwrap()));
        }
        found
    }

    async fn audited(&self) -> Vec<AuditEntry> {
        let query = AuditQuery {
            action: Some("app.event_published".into()),
            ..AuditQuery::default()
        };
        let ctx = World::ctx(self.seed.tenant, self.seed.owner);
        let log = &self.w.state.services.audit;
        log.list(&ctx, query).await.unwrap().items
    }

    /// The body of the core's route `event`, as the runtime API sends it.
    fn query(&self) -> Value {
        json!({
            "caller": {
                "tenant_id": self.seed.tenant,
                "app_id": self.seed.app,
                "principal": self.seed.app,
                "deployment_id": self.seed.live,
                "environment": "live",
            },
            "topic": "orders.created",
            "content": "{\"n\":1}",
        })
    }
}

pub(super) fn accepted(r: &Resp) -> (Uuid, u64) {
    assert_eq!(r.status, 202, "{}", r.text());
    let v = r.json().unwrap();
    let id = v["event_id"].as_str().unwrap().parse().unwrap();
    (id, v["subscribers"].as_u64().unwrap())
}

/// An event is stored for each app that listens to its topic with its scope: once for one key, as it
/// was sent, and as the event of the app of the token.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_event_is_stored_for_its_subscribers() {
    let s = shop(None).await;
    // Nobody listens yet: nothing is stored, and the key is not kept.
    let keyed = |body: &str| {
        post("orders.created", &s.token, body)
            .header("Idempotency-Key", "order-1")
            .header("traceparent", TRACE)
    };
    assert_eq!(accepted(&s.send(keyed("{\"n\":0}")).await).1, 0);
    s.receiver("one", "orders.created").await;
    s.receiver("all", "orders.*").await;
    assert!(s.due().await.is_empty());

    let body = "{ \"n\": 1, \"source\": \"another app\" }";
    let first = accepted(&s.send(keyed(body)).await);
    assert_eq!(first.1, 2);
    assert_eq!(accepted(&s.send(keyed(body)).await), first, "the same key");
    let r = s.send(keyed("{\"n\":2}")).await;
    refused_with(&r, 409, "idempotency_key_reused", "another content");

    // The pattern of `all` matches this topic, but its binding does not have the scope `books`.
    let r = s.send(post("orders.closed", &s.token, "{}")).await;
    assert_eq!(accepted(&r).1, 0);
    // The topic must be in the list; the name of the API is not enough.
    for topic in ["orders", "orders.paid", "shipping.created"] {
        let r = s.send(post(topic, &s.token, "{}")).await;
        refused_with(&r, 403, "permission_denied", topic);
    }

    let due = s.due().await;
    assert_eq!(due.len(), 2);
    for (e, content) in due {
        assert_eq!((e.id, content.as_str()), (first.0, body));
        assert_eq!(
            (e.topic.as_str(), e.scope.as_str()),
            ("orders.created", "read")
        );
        assert_eq!((e.app, e.on_behalf_of), (s.seed.app, None));
        assert_eq!(e.trace.as_deref(), Some(TRACE));
    }
    assert!(s.due().await.is_empty(), "one event");
    assert!(s.audited().await.is_empty(), "no person");
}

/// Sizes, shapes and keys that the contract does not allow, and a preview: nothing is stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_is_not_an_event_is_refused() {
    let s = shop(None).await;
    s.receiver("one", "orders.created").await;
    let largest = format!("{{\"x\":\"{}\"}}", "\\\"".repeat(128 * 1024 - 4));
    assert_eq!(largest.len(), 256 * 1024);
    let r = s.send(post("orders.created", &s.token, &largest)).await;
    assert_eq!(accepted(&r).1, 1);
    assert_eq!(s.due().await[0].1, largest);
    let large = format!("{largest} ");
    let r = s.send(post("orders.created", &s.token, &large)).await;
    refused_with(&r, 413, "payload_too_large", "one byte more");

    let many: serde_json::Map<_, _> = (0..201).map(|i| (format!("k{i}"), json!(i))).collect();
    let many = Value::Object(many).to_string();
    for body in ["", "[]", "1", "{\"a\":}", &many] {
        let r = s.send(post("orders.created", &s.token, body)).await;
        refused_with(&r, 400, "bad_request", body);
    }
    let long = "k".repeat(129);
    for key in ["two words", "", long.as_str()] {
        let req = post("orders.created", &s.token, "{}").header("Idempotency-Key", key);
        refused_with(&s.send(req).await, 400, "bad_request", key);
    }
    let req = post("orders.created", &s.token, "{}")
        .header("Idempotency-Key", "a")
        .header("Idempotency-Key", "b");
    refused_with(&s.send(req).await, 400, "bad_request", "two keys");
    let r = s.send(post("Orders", &s.token, "{}")).await;
    refused_with(&r, 400, "bad_request", "a bad topic");
    let preview = s.w.workload_token(&s.shop, Env::Preview).await.unwrap();
    let r = s.send(post("orders.created", preview.expose(), "{}")).await;
    refused_with(&r, 403, "permission_denied", "a preview");
    assert!(s.due().await.is_empty());
}

/// With a delegated token the event names the person, and the audit log says so once. A person who was
/// removed is in no stored event any more, and cannot cause a new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delegated_token_names_the_person() {
    let s = shop(None).await;
    s.receiver("one", "orders.created").await;
    s.receiver("two", "orders.created").await;
    let person = s.w.visitor(&s.seed).await.unwrap();
    let token = delegated(&s.w, &s.shop, person).await;
    let send = || post("orders.created", &token, "{\"note\":\"secret\"}");
    let (id, _) = accepted(&s.send(send().header("Idempotency-Key", "k")).await);
    accepted(&s.send(send().header("Idempotency-Key", "k")).await);
    let entries = s.audited().await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].actor.actor.id.0, s.seed.app.0);
    assert_eq!(entries[0].actor.on_behalf_of, Some(person));
    let data = json!({ "event": id, "topic": "orders.created", "subscribers": 2 });
    assert_eq!(entries[0].data, data);
    let due = s.due().await;
    assert!(due.iter().all(|(e, _)| e.on_behalf_of == Some(person)));
    assert_eq!(due.len(), 2);

    // This one waits while the person is removed.
    let three = s.receiver("three", "orders.created").await;
    accepted(&s.send(send()).await);
    let owner = World::ctx(s.seed.tenant, s.seed.owner);
    let tenants = &s.w.state.services.tenants;
    tenants.remove_member(&owner, person).await.unwrap();
    let r = s.send(send()).await;
    refused_with(&r, 401, "unauthenticated", "a removed person");
    let due = s.due().await;
    assert_eq!(due.len(), 1, "{three} has the event");
    assert_eq!(due[0].0.on_behalf_of, None);
}

/// An event has no place for an agent, so a delegated token that carries one publishes nothing: it would
/// name only the person. The same person without the agent passes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delegation_that_carries_an_agent_publishes_nothing() {
    let s = shop(None).await;
    s.receiver("one", "orders.created").await;
    let person = s.seed.owner;
    let agent = agent_user_token(&s.w, &s.seed, person).await;
    let ex = s.w.exchange(&s.token, &agent).await.unwrap();
    assert_eq!(ex.status, 200, "{}", ex.text());
    let ex = ex.json().unwrap();
    let token = ex["access_token"].as_str().unwrap();
    let (_, claims) = decode_unverified(token).unwrap();
    assert!(claims["agent"].is_string(), "no agent: {claims}");
    let r = s.send(post("orders.created", token, "{}")).await;
    refused_with(&r, 403, "permission_denied", "an agent");
    assert!(r.text().contains("agent"), "{}", r.text());
    assert!(s.due().await.is_empty());
    assert!(s.audited().await.is_empty());

    let token = delegated(&s.w, &s.shop, person).await;
    accepted(&s.send(post("orders.created", &token, "{}")).await);
    assert_eq!(s.due().await[0].0.on_behalf_of, Some(person));
    assert_eq!(s.audited().await.len(), 1);
}

/// The publisher, its version and the person come only from the token, also at the core.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_core_takes_the_publisher_only_from_the_token() {
    let s = shop(None).await;
    s.receiver("one", "orders.created").await;
    let other = s.w.seed_with("acme", "other", &[], "").await.unwrap();
    let other = s.w.workload_token(&other, Env::Live).await.unwrap();
    let route = async |token: Option<&str>, q: &Value| {
        let (status, body) = s.w.core_route("/event", token, q).await;
        let body: Value = serde_json::from_str(&body).unwrap_or_default();
        (
            status,
            body["state"].as_str().unwrap_or_default().to_owned(),
        )
    };
    let good = s.query();
    assert_eq!(route(None, &good).await.0, 401);
    assert_eq!(
        route(Some(other.expose()), &good).await.0,
        401,
        "another app"
    );
    // A person in the body is nobody.
    let mut named = good.clone();
    named["delegation"] = json!({ "bindings": [], "user": Uuid::now_v7(), "agent": null });
    assert_eq!(
        route(Some(&s.token), &named).await,
        (200, "accepted".into())
    );
    assert_eq!(s.due().await[0].0.on_behalf_of, None);
    // What the runtime API would refuse, the core refuses too.
    for (field, bad, state) in [
        ("content", json!("[1]"), "invalid"),
        ("idempotency_key", json!("two words"), "invalid"),
        ("topic", json!("orders.paid"), "undeclared"),
    ] {
        let mut q = good.clone();
        q[field] = bad;
        assert_eq!(route(Some(&s.token), &q).await, (200, state.into()));
    }

    let preview = s.w.workload_token(&s.shop, Env::Preview).await.unwrap();
    let mut q = good.clone();
    q["caller"]["deployment_id"] = json!(s.seed.preview);
    q["caller"]["environment"] = json!("preview");
    q["caller"]["principal"] = json!(principal_of(&World::identity(&s.seed, Env::Preview)));
    let got = route(Some(preview.expose()), &q).await;
    assert_eq!(got, (200, "undeclared".into()), "a preview");

    // A new version is live: the token of the old one publishes nothing.
    let owner = World::ctx(s.seed.tenant, s.seed.owner);
    let live =
        s.w.publish(&owner, s.seed.app, s.seed.preview)
            .await
            .unwrap();
    assert_eq!(route(Some(&s.token), &good).await, (200, "gone".into()));
    let token = s.w.token_for(&s.seed, live, Env::Live);
    let mut q = good.clone();
    q["caller"]["deployment_id"] = json!(live);
    assert_eq!(route(Some(&token), &q).await, (200, "accepted".into()));
    // And off is off.
    s.w.state.services.apps.set_events_enabled(false);
    assert_eq!(route(Some(&token), &q).await, (200, "off".into()));
}

/// Refused publishes count too, before the core is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_publishes_count_in_the_rate() {
    let s = shop(Some(Caps {
        events_per_app: 4,
        events_per_tenant: 6,
        ..Caps::default()
    }))
    .await;
    s.receiver("one", "orders.created").await;
    let keyed = |body: &str| post("orders.created", &s.token, body).header("Idempotency-Key", "k");
    accepted(&s.send(keyed("{}")).await);
    for _ in 0..2 {
        let r = s.send(keyed("{\"other\":1}")).await;
        refused_with(&r, 409, "idempotency_key_reused", "another content");
    }
    let r = s.send(post("orders.created", &s.token, "no")).await;
    refused_with(&r, 400, "bad_request", "not JSON");
    let r = s.send(keyed("{}")).await;
    refused_with(&r, 429, "rate_limited", "the app's rate");
    let wait: u64 = r.header("retry-after").unwrap().parse().unwrap();
    assert!((1..=60).contains(&wait));
}

pub(super) const MARKER: &str = "evt-marker-51d0";
pub(super) static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Keeps the log lines with the marker, of all threads.
struct Marked;

impl std::io::Write for Marked {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        let text = String::from_utf8_lossy(line);
        if text.contains(MARKER) {
            LINES.lock().unwrap().push(text.into_owned());
        }
        Ok(line.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Keeps the log lines of every level from now on.
pub(super) fn watch_logs() {
    static GLOBAL: Once = Once::new();
    GLOBAL.call_once(|| {
        let sub = tracing_subscriber::fmt()
            .with_writer(|| Marked)
            .with_ansi(false)
            .with_env_filter("debug,ruum_core=trace,ruum_api=trace,ruum_runtime_api=trace")
            .finish();
        tracing::subscriber::set_global_default(sub).expect("the only global subscriber");
    });
}

/// A marker in the content and in the key is in no log line of any level and in no answer, for an
/// accepted event and for each refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_content_is_in_no_log_and_no_error() {
    watch_logs();
    tracing::debug!("a control: {MARKER}");
    assert_eq!(LINES.lock().unwrap().len(), 1, "the lines are kept");

    let s = shop(None).await;
    s.receiver("one", "orders.created").await;
    let content = format!("{{\"{MARKER}\":\"{MARKER}\"}}");
    let send = |topic: &str, body: &str, key: &str| {
        post(topic, &s.token, body)
            .header("Idempotency-Key", key)
            .header("traceparent", MARKER)
    };
    let (long, other) = (format!("{MARKER} {MARKER}"), format!("{MARKER}-2"));
    let many = format!("{{\"{MARKER}\":\"{}\"}}", "x".repeat(256 * 1024));
    for (status, topic, body, key) in [
        (202, "orders.created", content.as_str(), MARKER),
        (202, "orders.created", &content, MARKER),
        (202, "orders.closed", &content, &other),
        (409, "orders.created", "{}", MARKER),
        (400, "orders.created", &content, &long),
        (400, "orders.created", &content[1..], MARKER),
        (400, "orders.created", &content[..content.len() - 1], MARKER),
        (413, "orders.created", &many, MARKER),
        (403, "orders.paid", &content, MARKER),
    ] {
        let r = s.send(send(topic, body, key)).await;
        assert_eq!(r.status, status, "{}", r.text());
        assert!(!r.text().contains(MARKER), "{}", r.text());
    }
    let person = s.w.visitor(&s.seed).await.unwrap();
    let token = delegated(&s.w, &s.shop, person).await;
    let r = s.send(post("orders.created", &token, &content)).await;
    accepted(&r);
    let audited = serde_json::to_string(&s.audited().await).unwrap();
    assert!(audited.contains("orders.created") && !audited.contains(MARKER));
    // The core fails: here its body is not what the route takes.
    let mut q = s.query();
    q["content"] = json!({ MARKER: MARKER });
    assert_eq!(s.w.core_route("/event", Some(&s.token), &q).await.0, 422);
    let lines = LINES.lock().unwrap();
    assert_eq!(lines.len(), 1, "{lines:?}");
}

/// A trashed app publishes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_app_in_the_trash_publishes_nothing() {
    let s = shop(None).await;
    s.receiver("one", "orders.created").await;
    let owner = World::ctx(s.seed.tenant, s.seed.owner);
    let nodes = &s.w.state.services.nodes;
    nodes.trash(&owner, s.seed.app, None).await.unwrap();
    let (status, body) = s.w.core_route("/event", Some(&s.token), &s.query()).await;
    assert_eq!((status, body.contains("gone")), (200, true), "{body}");
    let store = s.w.state.services.apps.store();
    let live = store
        .get_deployment(s.seed.tenant, s.seed.app, s.seed.live)
        .await
        .unwrap();
    assert_eq!(live.unwrap().environment, Environment::Live);
    assert!(s.due().await.is_empty());
}
