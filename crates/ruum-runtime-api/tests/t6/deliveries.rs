//! Card R-6c: the delivery of events to the subscribing apps: the loop and the request to the app, against the
//! in-memory core. The rules of the core with a clock have tests in `ruum-core`
//! (`apps/bindings/tests/deliveries.rs`), its stores a conformance suite.

use super::cold::{cold_world, held_port, image, scaled_to_zero};
use super::events::{LINES, MARKER, SHOP, TRACE, accepted, post, watch_logs};
use super::jobs::{TOKEN, turn_on};
use super::security::refused_with;
use super::support::*;
use async_trait::async_trait;
use ruum_core::apps::events::delivery::EventDelivery;
use ruum_core::apps::events::delivery::wire::{
    ADDRESS, AddressAnswer, AddressQuery, CLAIM, DONE, DeliveryDone, DeliveryEnd, DeliveryRef,
    DoneAnswer, NotCalled, START, StartAnswer,
};
use ruum_core::apps::events::memory::MemoryEventStore;
use ruum_core::apps::events::{
    AppEvents, EventLimits, EventSource, PlainEvent, Published, WantedSubscription,
};
use ruum_core::apps::store::memory::MemoryAppStore;
use ruum_core::apps::store::{
    Archive, BindingQuery, DeploymentSource, DeploymentState, Environment as RecordEnv,
    NewDeployment, RevokeReason,
};
use ruum_core::ids::NodeId;
use ruum_core::runtime::{Environment, SecretValue, WorkloadIdentity};
use ruum_runtime_api::core_api::{CoreError, CoreResult};
use ruum_runtime_api::events::{Deliverer, EventCore, Settings, StopSignal};
use ruum_runtime_api::limits::Caps;
use ruum_runtime_api::scheduler::HttpJobCore;
use ruum_testkit::gateway::{Binding, BindingKind, Env, Req, RuntimeApiWorld};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

/// What an app answers.
#[derive(Clone, Copy, Debug)]
enum Reply {
    /// The status line and more headers.
    With(&'static str),
    /// `200` after this time.
    After(Duration),
    /// `200` and a body without an end.
    Endless,
    /// Closes the connection.
    Nothing,
}

const OK: Reply = Reply::With("200 OK");

#[derive(Clone, Debug)]
struct Got {
    line: String,
    headers: BTreeMap<String, String>,
    body: String,
}

impl Got {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }

    fn event(&self) -> Uuid {
        self.json()["id"].as_str().unwrap().parse().unwrap()
    }
}

/// An app that keeps its requests and answers with the replies in turn, then with the last one.
#[derive(Clone)]
struct Hook {
    url: String,
    got: Arc<Mutex<Vec<Got>>>,
    /// The bytes of an endless answer that went out.
    sent: Arc<AtomicUsize>,
}

impl Hook {
    async fn listen(replies: &[Reply]) -> Self {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        Self::serve(l, replies)
    }

    fn serve(l: tokio::net::TcpListener, replies: &[Reply]) -> Self {
        let hook = Self {
            url: format!("http://{}", l.local_addr().unwrap()),
            got: Arc::default(),
            sent: Arc::default(),
        };
        let (me, replies) = (hook.clone(), replies.to_vec());
        tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                let (me, replies) = (me.clone(), replies.clone());
                tokio::spawn(async move { me.answer(s, &replies).await });
            }
        });
        hook
    }

    async fn answer(self, mut s: tokio::net::TcpStream, replies: &[Reply]) -> Option<()> {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(s.read_u8().await.ok()?);
        }
        let head = String::from_utf8(head).unwrap();
        let mut lines = head.lines();
        let line = lines.next().unwrap().to_owned();
        let pairs = lines.filter_map(|l| l.split_once(": "));
        let headers: BTreeMap<_, _> = pairs
            .map(|(k, v)| (k.to_ascii_lowercase(), v.to_owned()))
            .collect();
        let mut body = vec![0; headers["content-length"].parse().unwrap()];
        s.read_exact(&mut body).await.ok()?;
        let body = String::from_utf8(body).unwrap();
        let n = {
            let mut got = self.got.lock().unwrap();
            got.push(Got {
                line,
                headers,
                body,
            });
            got.len()
        };
        let status = match *replies.get(n - 1).unwrap_or(replies.last().unwrap()) {
            Reply::With(status) => status,
            Reply::After(t) => {
                tokio::time::sleep(t).await;
                "200 OK"
            }
            Reply::Endless => {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await;
                while s.write_all(&[b'x'; 16 * 1024]).await.is_ok() {
                    self.sent.fetch_add(16 * 1024, SeqCst);
                }
                return None;
            }
            Reply::Nothing => return None,
        };
        let answer = format!("HTTP/1.1 {status}\r\nContent-Length: 2\r\n\r\nok");
        s.write_all(answer.as_bytes()).await.ok()
    }

    fn got(&self) -> Vec<Got> {
        self.got.lock().unwrap().clone()
    }

    fn hits(&self) -> usize {
        self.got.lock().unwrap().len()
    }

    async fn until_hits(&self, n: usize) {
        for _ in 0..500 {
            if self.hits() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the app got {} of {n} requests", self.hits());
    }
}

/// Changes the core's answer to the nth question for an address (from 0).
type Addresses = Box<dyn Fn(usize, AddressAnswer) -> AddressAnswer + Send + Sync>;

/// The core's service with faults, keeping how each delivery ended.
struct Core {
    svc: EventDelivery,
    addresses: Mutex<Option<Addresses>>,
    asked: AtomicUsize,
    claims: AtomicUsize,
    claim_takes: Duration,
    ends: Mutex<Vec<DeliveryEnd>>,
}

fn core<T>(r: ruum_core::Result<T>) -> CoreResult<T> {
    r.map_err(|e| CoreError(e.to_string()))
}

#[async_trait]
impl EventCore for Core {
    async fn claim(&self, limit: u32) -> CoreResult<Vec<DeliveryRef>> {
        self.claims.fetch_add(1, SeqCst);
        let claimed = core(self.svc.claim(limit).await);
        tokio::time::sleep(self.claim_takes).await;
        claimed
    }
    async fn start(&self, r: &DeliveryRef) -> CoreResult<StartAnswer> {
        core(self.svc.start(r).await)
    }
    async fn address(&self, q: &AddressQuery) -> CoreResult<AddressAnswer> {
        let n = self.asked.fetch_add(1, SeqCst);
        let answer = core(self.svc.address(q).await)?;
        Ok(match &*self.addresses.lock().unwrap() {
            Some(change) => change(n, answer),
            None => answer,
        })
    }
    async fn done(&self, d: &DeliveryDone) -> CoreResult<DoneAnswer> {
        self.ends.lock().unwrap().push(d.end);
        core(self.svc.done(d).await)
    }
}

fn settings() -> Settings {
    Settings {
        poll: Duration::from_millis(50),
        wake_limit: Duration::from_secs(10),
        connect_limit: Duration::from_secs(5),
        answer_limit: Duration::from_secs(5),
        ..Settings::default()
    }
}

/// One replica of the runtime API.
struct Replica {
    core: Arc<Core>,
    loops: Arc<Deliverer>,
    stop: tokio::sync::watch::Sender<bool>,
}

impl Replica {
    fn new(w: &World) -> Self {
        Self::with(w, settings(), Duration::ZERO)
    }

    fn with(w: &World, settings: Settings, claim_takes: Duration) -> Self {
        let core = Arc::new(Core {
            svc: EventDelivery::new(&w.state.services),
            addresses: Mutex::default(),
            asked: AtomicUsize::new(0),
            claims: AtomicUsize::new(0),
            claim_takes,
            ends: Mutex::default(),
        });
        let (stop, signal) = StopSignal::new();
        let loops = Deliverer::new(w.rt.clone(), core.clone(), settings, signal);
        Self { core, loops, stop }
    }

    /// One round, and the end of its deliveries: how they ended.
    async fn round(&self) -> Vec<DeliveryEnd> {
        for task in self.loops.round().await.unwrap() {
            task.await.unwrap();
        }
        std::mem::take(&mut *self.core.ends.lock().unwrap())
    }
}

struct Scene {
    w: World,
    events: Arc<MemoryEventStore>,
    store: Arc<MemoryAppStore>,
}

/// A world with events on and a live publisher `shop` in `acme`.
async fn scene() -> Scene {
    let (services, handles) = ruum_core::Services::in_memory_with_handles();
    let events = Arc::new(MemoryEventStore::new(Some(handles.journal)));
    let store = Arc::new(MemoryAppStore::new(None));
    let (e, s) = (events.clone(), store.clone());
    let tweak: Tweak = Arc::new(move |services: &mut ruum_core::Services| {
        let mut parts = ruum_core::apps::AppParts::memory(None);
        (parts.events, parts.store) = (e.clone(), s.clone());
        ruum_core::apps::install(services, parts).unwrap();
        turn_on(services);
    });
    let opts = Opts {
        events: true,
        ..Opts::default()
    };
    let state = ruum_api::AppState::new(services, ruum_api::ApiConfig::default());
    let w = World::over(state, opts, Some(tweak)).await.unwrap();
    w.seed_with("acme", "shop", &[], SHOP).await.unwrap();
    Scene { w, events, store }
}

fn shop_of(w: &World, tenant: &str) -> AppSeed {
    let seeds = w.seeds.lock().unwrap();
    let found = seeds
        .apps
        .values()
        .find(|s| s.tenant_slug == tenant && s.slug.starts_with("shop"));
    found.unwrap().clone()
}

/// A live `node22` app that gets `orders.created` of the shop at `path`, with a real binding.
async fn receiver(w: &World, tenant: &str, name: &str, path: &str) -> AppSeed {
    let binding = Binding {
        name: "shop".into(),
        kind: BindingKind::App {
            app_slug: shop_of(w, tenant).slug,
            api: "orders".into(),
            tenant_slug: None,
        },
        on_behalf_of_user: false,
        delegate: false,
    };
    let source = EventSource::App {
        app: shop_of(w, tenant).app,
        api: "orders".into(),
        scopes: vec!["read".into()],
    };
    listener(w, tenant, name, path, (binding, "orders.created", source)).await
}

/// A live `node22` app that gets one topic through its only binding.
async fn listener(
    w: &World,
    tenant: &str,
    name: &str,
    path: &str,
    (binding, topic, source): (Binding, &str, EventSource),
) -> AppSeed {
    let bound = binding.name.clone();
    let app = w.seed_with(tenant, name, &[binding], "").await.unwrap();
    let mut seed = w.seed(&app).unwrap();
    seed.live = Uuid::now_v7();
    let subscribes = json!([{ "binding": bound, "topic": topic, "path": path }]);
    let d = NewDeployment {
        image_digest: None,
        id: seed.live,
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
        manifest: Some(json!({
            "runtime": "node22", "start": "node s.js", "events": { "subscribes": subscribes }
        })),
        stages: json!([]),
        migrations: json!([]),
        published_from: None,
        expires_at: None,
    };
    let apps = &w.state.services.apps;
    let ctx = World::ctx(seed.tenant, seed.owner);
    apps.store().insert_deployment(&ctx, d).await.unwrap();
    let source = match source {
        // The folder that the world made for the binding.
        EventSource::Node(_) => EventSource::Node(target_of(w, &seed).await),
        app => app,
    };
    let wanted = [WantedSubscription {
        binding: bound,
        topic: topic.into(),
        source,
    }];
    let events = &apps.deps().events;
    let n = events.set_subscriptions(seed.tenant, seed.app, &wanted);
    assert_eq!(n.await.unwrap(), 1);
    seed
}

/// The target of the only binding of an app.
async fn target_of(w: &World, of: &AppSeed) -> NodeId {
    let q = BindingQuery {
        principal: Some(of.app.0),
        active_only: true,
        limit: 10,
        ..BindingQuery::default()
    };
    let store = w.state.services.apps.store();
    let rows = store.list_bindings(of.tenant, &q).await.unwrap();
    assert_eq!(rows.len(), 1);
    rows[0].target_node_id
}

/// Publishes past the HTTP edge and its rates.
async fn publish(w: &World, tenant: &str, content: &str) -> Uuid {
    let shop = shop_of(w, tenant);
    let s = &w.state.services;
    let events = AppEvents::new(s.apps.deps().events.clone(), s.tenant_keys.clone());
    let event = PlainEvent {
        tenant: shop.tenant,
        app: shop.app,
        topic: "orders.created",
        scope: "read",
        content: content.as_bytes(),
        idempotency_key: None,
        on_behalf_of: None,
        trace: None,
    };
    let limits = EventLimits {
        app_rate: 1_000_000,
        tenant_rate: 1_000_000,
        ..EventLimits::of(ruum_core::tenants::Plan::Team)
    };
    match events.publish(event, &limits).await.unwrap() {
        Published::Accepted { event, .. } => event,
        other => panic!("{other:?}"),
    }
}

impl Scene {
    async fn receiver(&self, name: &str, hook: &Hook) -> AppSeed {
        let seed = receiver(&self.w, "acme", name, "/hook").await;
        self.w.rt.upstreams.set(seed.app, &hook.url);
        seed
    }

    fn pass(&self, by: Duration) {
        self.events.age(by);
        self.store.age_bindings(by);
    }
}

/// Ends the bindings of the app; its subscriptions stay, as after a late sync.
async fn end_bindings(w: &World, of: &AppSeed) {
    let s = &w.state.services;
    let q = BindingQuery {
        principal: Some(of.app.0),
        active_only: true,
        limit: 10,
        ..BindingQuery::default()
    };
    let store = s.apps.store();
    let rows = store.list_bindings(of.tenant, &q).await.unwrap();
    let ids: Vec<Uuid> = rows.iter().map(|b| b.id).collect();
    assert_eq!(ids.len(), 1);
    let ctx = World::ctx(of.tenant, of.owner);
    let gone = RevokeReason::TargetGone;
    let ended = store.revoke_bindings(&ctx, &*s.authz, &ids, gone).await;
    assert_eq!(ended.unwrap().len(), 1);
}

fn not_called(reason: NotCalled) -> DeliveryEnd {
    DeliveryEnd::NotCalled { reason }
}

fn answered(status: u16) -> DeliveryEnd {
    DeliveryEnd::Answered {
        status,
        retry_after: None,
    }
}

/// Card R-6e: a new folder in the bound folder goes to the app over HTTP, and a change between the request and
/// the connection sends the new state, never the old one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_of_the_bound_folder_goes_to_the_app() {
    let s = scene().await;
    let w = &s.w;
    let services = &w.state.services;
    let hook = Hook::listen(&[OK]).await;
    let binding = Binding {
        name: "files".into(),
        kind: BindingKind::Folder(Vec::new()),
        on_behalf_of_user: false,
        delegate: false,
    };
    let source = EventSource::Node(NodeId::new());
    let of = (binding, "node.created", source);
    let seed = listener(w, "acme", "reader", "/files", of).await;
    w.rt.upstreams.set(seed.app, &hook.url);
    let ctx = World::ctx(seed.tenant, seed.owner);
    let new = ruum_core::nodes::NewNode {
        parent_id: target_of(w, &seed).await,
        name: "Plans".into(),
        kind: ruum_core::nodes::NodeKind::Folder,
        node_type: None,
        link: None,
        on_conflict: ruum_core::nodes::OnConflict::Fail,
    };
    let made = services.nodes.create(&ctx, new).await.unwrap().value;
    let read = ruum_core::apps::events::nodes::read_tenant(services, seed.tenant);
    read.await.unwrap();

    let replica = Replica::new(w);
    let changed = not_called(NotCalled::Changed);
    *replica.core.addresses.lock().unwrap() = Some(Box::new(|n, answer| match n {
        0 => AddressAnswer::No {
            reason: NotCalled::Changed,
        },
        _ => answer,
    }));
    assert_eq!(replica.round().await, [changed]);
    assert_eq!(hook.hits(), 0);
    assert_eq!(replica.round().await, [answered(200)]);
    let got = hook.got().remove(0);
    assert_eq!(got.line, "POST /files HTTP/1.1");
    let b = got.json();
    assert_eq!(
        (&b["topic"], &b["source"]),
        (&json!("node.created"), &json!("ruum"))
    );
    assert_eq!(
        (&b["data"]["node_id"], &b["data"]["name"]),
        (&json!(made.id), &json!("Plans"))
    );
    assert!(
        !got.body.contains(&seed.owner.to_string()),
        "no ID of the platform"
    );
    // Its token opens nothing.
    let workload = w.token_for(&seed, seed.live, Env::Live);
    let r = w
        .exchange(&workload, &got.headers["ruum-user"])
        .await
        .unwrap();
    refused_with(&r, 403, "permission_denied", "the receiver");
}

/// From `publishAppEvent` to the app over HTTP, with the credential of the runtime API; and what the token of
/// the event is good for elsewhere: nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_event_goes_to_its_receiver_and_its_token_is_good_for_nothing_else() {
    let s = scene().await;
    let w = &s.w;
    let hook = Hook::listen(&[OK]).await;
    let seed = s.receiver("garden", &hook).await;
    let other = w.seed_with("acme", "other", &[], "").await.unwrap();
    let url = format!("http://{}", w.internal);
    let http = HttpJobCore::new(&url, SecretValue::new(TOKEN)).unwrap();
    let (stop, signal) = StopSignal::new();
    let loops = Deliverer::new(w.rt.clone(), Arc::new(http), settings(), signal);
    let task = tokio::spawn(loops.clone().run());

    let shop = shop_of(w, "acme");
    let token = w.token_for(&shop, shop.live, Env::Live);
    let data = "{\"order\": 17}";
    let req = post("orders.created", &token, data).header("traceparent", TRACE);
    let (id, subscribers) = accepted(&w.send(req).await.unwrap());
    assert_eq!(subscribers, 1);
    hook.until_hits(1).await;
    stop.send(true).unwrap();
    task.await.unwrap();
    loops.idle().await;
    let all = hook.got();
    assert_eq!(all.len(), 1);
    let got = &all[0];
    assert_eq!(got.line, "POST /hook HTTP/1.1");
    let names: Vec<&str> = got.headers.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "accept",
            "content-length",
            "content-type",
            "host",
            "ruum-request-id",
            "ruum-user",
            "traceparent"
        ]
    );
    assert_eq!(got.headers["content-type"], "application/json");
    assert_eq!(got.headers["traceparent"][..36], TRACE[..36]);
    assert_ne!(got.headers["traceparent"], TRACE, "a span of its own");
    assert_eq!(got.event(), id);
    assert_eq!(got.json()["data"], json!({ "order": 17 }));

    // The token: no person of the app, no app, no user, neither for the receiver nor for another app.
    let event_token = &got.headers["ruum-user"];
    let workload = w.token_for(&seed, seed.live, Env::Live);
    let r = w.exchange(&workload, event_token).await.unwrap();
    refused_with(&r, 403, "permission_denied", "the receiver");
    let hint = &r.json().unwrap()["error"]["hint"];
    assert_eq!(hint, "actor_not_exchanged");
    let theirs = w.workload_token(&other, Env::Live).await.unwrap();
    let r = w.exchange(theirs.expose(), event_token).await.unwrap();
    assert!(matches!(r.status, 401 | 403), "{}", r.text());
    for path in ["/v1/self", "/v1/events/orders.created"] {
        let req = if path == "/v1/self" {
            Req::get(INTERNAL_HOST, path)
        } else {
            Req::post(INTERNAL_HOST, path)
        };
        let req = req.header("Authorization", &format!("Bearer {event_token}"));
        assert_eq!(w.send(req).await.unwrap().status, 401, "{path}");
    }
    // Nor on the REST API of Ruum itself.
    let me = axum::http::Request::get("/v1/me")
        .header("Authorization", format!("Bearer {event_token}"))
        .body(axum::body::Body::empty())
        .unwrap();
    let rest = ruum_api::router(w.state.clone());
    let r = tower::ServiceExt::oneshot(rest, me).await.unwrap();
    assert_eq!(r.status(), 401);

    // The routes: only with the credential of the runtime API.
    let none = json!({ "limit": 5 });
    for route in [CLAIM, START, ADDRESS, DONE] {
        for bearer in [
            None,
            Some(workload.as_str()),
            Some("wrong"),
            Some(event_token),
            Some(""),
        ] {
            let (status, body) = w.core_route(route, bearer, &none).await;
            assert_eq!((status, body.as_str()), (401, ""), "{route} {bearer:?}");
        }
    }
    let (status, body) = w.core_route(CLAIM, Some(TOKEN), &none).await;
    assert_eq!((status, body.as_str()), (200, "{\"deliveries\":[]}"));
}

/// One replica is killed while the app works on the event. The other one sends it again after the lease, not
/// before: each event comes at least once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_killed_replica_loses_no_event() {
    let s = scene().await;
    let hook = Hook::listen(&[Reply::After(Duration::from_secs(60)), OK]).await;
    s.receiver("garden", &hook).await;
    let (one, two) = (Replica::new(&s.w), Replica::new(&s.w));
    let first = publish(&s.w, "acme", "{}").await;
    let second = publish(&s.w, "acme", "{}").await;
    let tasks = one.loops.round().await.unwrap();
    assert_eq!(tasks.len(), 1);
    hook.until_hits(1).await;
    assert!(two.round().await.is_empty(), "the lease holds");
    for t in &tasks {
        t.abort();
    }
    s.pass(Duration::from_secs(238));
    assert!(two.round().await.is_empty(), "the lease holds");
    s.pass(Duration::from_secs(3));
    // The lease ended as a failed try, so the next event is first.
    assert_eq!(two.round().await, [answered(200)]);
    s.pass(Duration::from_secs(13));
    assert_eq!(two.round().await, [answered(200)]);
    let ids: Vec<Uuid> = hook.got().iter().map(Got::event).collect();
    assert_eq!(ids, [first, second, first]);
    assert_eq!(hook.got()[2].json()["attempt"], 2);
    assert!(two.round().await.is_empty());
}

/// Replicas that run at the same time: each event once, when nothing fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replicas_share_the_events() {
    let s = scene().await;
    let hook = Hook::listen(&[OK]).await;
    for i in 0..3 {
        s.receiver(&format!("garden-{i}"), &hook).await;
    }
    let mut want = HashSet::new();
    for _ in 0..20 {
        want.insert(publish(&s.w, "acme", "{}").await);
    }
    let all: Vec<Replica> = (0..3).map(|_| Replica::new(&s.w)).collect();
    let tasks: Vec<_> = all
        .iter()
        .map(|r| tokio::spawn(r.loops.clone().run()))
        .collect();
    hook.until_hits(60).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    for r in &all {
        r.stop.send(true).unwrap();
    }
    for t in tasks {
        t.await.unwrap();
    }
    let got = hook.got();
    assert_eq!(got.len(), 60, "no repeat");
    let ids: HashSet<Uuid> = got.iter().map(Got::event).collect();
    assert_eq!(ids, want);
}

/// Every way an app can answer. A redirect is a failure, and nobody follows it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answers_are_bounded_and_no_redirect_is_followed() {
    let s = scene().await;
    let other = Hook::listen(&[OK]).await;
    let there: &'static str = Box::leak(
        format!("307 Temporary Redirect\r\nLocation: {}/hook", other.url).into_boxed_str(),
    );
    let waits = DeliveryEnd::Answered {
        status: 503,
        retry_after: Some(7),
    };
    for (i, (reply, want)) in [
        (Reply::With("204 No Content\r\nX: y"), answered(204)),
        (Reply::With(there), answered(307)),
        (Reply::With("404 Not Found"), answered(404)),
        (Reply::With("200 OK\r\nRetry-After: 7"), answered(200)),
        (Reply::With("503 Busy\r\nRetry-After: 7"), waits),
        (Reply::With("429 Busy\r\nRetry-After: soon"), answered(429)),
        (Reply::Endless, answered(200)),
        (Reply::Nothing, DeliveryEnd::NoAnswer),
        (Reply::After(Duration::from_secs(60)), DeliveryEnd::TimedOut),
    ]
    .into_iter()
    .enumerate()
    {
        let hook = Hook::listen(&[reply]).await;
        let seed = s.receiver(&format!("garden-{i}"), &hook).await;
        let fast = Settings {
            answer_limit: Duration::from_millis(1500),
            ..settings()
        };
        let replica = Replica::with(&s.w, fast, Duration::ZERO);
        publish(&s.w, "acme", "{}").await;
        // The earlier apps get it too, as far as they are not waiting.
        let began = Instant::now();
        for task in replica.loops.round().await.unwrap() {
            task.await.unwrap();
        }
        assert!(began.elapsed() < Duration::from_secs(5), "{reply:?}");
        assert_eq!(hook.hits(), 1, "{reply:?}");
        assert!(
            replica.core.ends.lock().unwrap().contains(&want),
            "{reply:?}"
        );
        // 64 KiB are read; the rest is what the sockets take.
        assert!(hook.sent.load(SeqCst) < 16 * 1024 * 1024);
        s.events_end(seed.tenant, seed.app).await;
    }
    assert_eq!(other.hits(), 0, "the redirect was followed");
}

impl Scene {
    async fn events_end(&self, tenant: ruum_core::TenantId, app: ruum_core::NodeId) {
        let events = &self.w.state.services.apps.deps().events;
        events.set_subscriptions(tenant, app, &[]).await.unwrap();
    }
}

/// A path cannot change where the request goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_host_is_only_the_address_of_the_core() {
    let s = scene().await;
    let (hook, other) = (Hook::listen(&[OK]).await, Hook::listen(&[OK]).await);
    let host = other.url.strip_prefix("http:").unwrap();
    let path = format!("{host}/hook");
    let seed = receiver(&s.w, "acme", "garden", &path).await;
    s.w.rt.upstreams.set(seed.app, &hook.url);
    publish(&s.w, "acme", "{}").await;
    assert_eq!(Replica::new(&s.w).round().await, [answered(200)]);
    assert_eq!((hook.hits(), other.hits()), (1, 0));
    assert_eq!(hook.got()[0].line, format!("POST {path} HTTP/1.1"));
}

/// The app does not listen yet, and meanwhile its address goes to a sandbox of somebody else, or its binding
/// ends: each try asks the core first, so nobody gets the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_try_asks_for_the_address_and_the_binding_again() {
    for binding_ends in [false, true] {
        let s = scene().await;
        let w = &s.w;
        let hook = Hook::listen(&[OK]).await;
        let seed = receiver(w, "acme", "garden", "/hook").await;
        let replica = Replica::new(w);
        let (port, socket) = held_port();
        let old = AddressAnswer::Ready {
            upstream_url: Some(format!("http://127.0.0.1:{port}")),
        };
        let right = AddressAnswer::Ready {
            upstream_url: Some(hook.url.clone()),
        };
        *replica.core.addresses.lock().unwrap() = Some(Box::new(move |n, answer| match answer {
            AddressAnswer::Ready { .. } if n < 3 || binding_ends => old.clone(),
            AddressAnswer::Ready { .. } => right.clone(),
            no => no,
        }));
        publish(w, "acme", "{}").await;
        let tasks = replica.loops.round().await.unwrap();
        while replica.core.asked.load(SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let taken = if binding_ends {
            end_bindings(w, &seed).await;
            while replica.core.ends.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Hook::serve(socket.listen(16).unwrap(), &[OK])
        } else {
            while replica.core.asked.load(SeqCst) < 4 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            Hook::serve(socket.listen(16).unwrap(), &[OK])
        };
        for t in tasks {
            t.await.unwrap();
        }
        let want = if binding_ends {
            not_called(NotCalled::SubscriptionEnded)
        } else {
            answered(200)
        };
        assert_eq!(*replica.core.ends.lock().unwrap(), [want]);
        assert_eq!(hook.hits(), usize::from(!binding_ends));
        assert_eq!(taken.hits(), 0, "the one that got the address later");
    }
}

/// An app that never listens: no attempt counts, and the wait for it is bounded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_that_does_not_listen_gets_it_later() {
    let s = scene().await;
    let seed = receiver(&s.w, "acme", "garden", "/hook").await;
    let (port, socket) = held_port();
    let url = format!("http://127.0.0.1:{port}");
    s.w.rt.upstreams.set(seed.app, url);
    publish(&s.w, "acme", "{}").await;
    let hasty = Settings {
        connect_limit: Duration::from_millis(600),
        ..settings()
    };
    let replica = Replica::with(&s.w, hasty, Duration::ZERO);
    let silent = not_called(NotCalled::NotListening);
    assert_eq!(replica.round().await, [silent]);
    let hook = Hook::serve(socket.listen(16).unwrap(), &[OK]);
    assert!(replica.round().await.is_empty());
    s.pass(Duration::from_secs(31));
    assert_eq!(replica.round().await, [answered(200)]);
    assert_eq!(hook.got()[0].json()["attempt"], 1);
}

/// A space with 1,000 events for apps that never answer, and another space with one event: that one waits no
/// longer than two polls.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_receivers_of_one_space_do_not_delay_another() {
    let s = scene().await;
    let w = &s.w;
    let slow = Hook::listen(&[Reply::After(Duration::from_secs(60))]).await;
    for i in 0..6 {
        s.receiver(&format!("slow-{i}"), &slow).await;
    }
    for _ in 0..1000 {
        publish(w, "acme", "{}").await;
    }
    w.seed_with("globex", "shop", &[], SHOP).await.unwrap();
    let quick = Hook::listen(&[OK]).await;
    let seed = receiver(w, "globex", "garden", "/hook").await;
    w.rt.upstreams.set(seed.app, &quick.url);
    let real = Settings {
        answer_limit: Duration::from_secs(30),
        ..Settings::default()
    };
    let replica = Replica::with(w, real, Duration::ZERO);
    let task = tokio::spawn(replica.loops.clone().run());
    slow.until_hits(4).await;
    for n in 1..=3 {
        publish(w, "globex", "{}").await;
        let began = Instant::now();
        quick.until_hits(n).await;
        assert!(began.elapsed() < real.poll * 2, "{:?}", began.elapsed());
    }
    assert_eq!(slow.hits(), 4, "the places of one space");
    task.abort();
}

/// After the signal to stop: what runs ends well, nothing is claimed, and a claim that was on its way goes back
/// at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_stops_claims_nothing() {
    let s = scene().await;
    let hook = Hook::listen(&[Reply::After(Duration::from_millis(400)), OK]).await;
    s.receiver("garden", &hook).await;
    publish(&s.w, "acme", "{}").await;
    publish(&s.w, "acme", "{}").await;
    let one = Replica::new(&s.w);
    let task = tokio::spawn(one.loops.clone().run());
    hook.until_hits(1).await;
    one.stop.send(true).unwrap();
    task.await.unwrap();
    let claims = one.core.claims.load(SeqCst);
    one.loops.idle().await;
    assert_eq!(*one.core.ends.lock().unwrap(), [answered(200)]);
    assert!(one.loops.round().await.unwrap().is_empty());
    assert_eq!(one.core.claims.load(SeqCst), claims);

    let late = Replica::with(&s.w, settings(), Duration::from_millis(300));
    let task = tokio::spawn(late.loops.clone().run());
    while late.core.claims.load(SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    late.stop.send(true).unwrap();
    task.await.unwrap();
    late.loops.idle().await;
    let back = not_called(NotCalled::Stopping);
    assert_eq!(*late.core.ends.lock().unwrap(), [back]);
    assert_eq!(hook.hits(), 1, "the app was not called");
    let next = Replica::new(&s.w);
    assert_eq!(next.round().await, [answered(200)], "at once");
    assert_eq!(hook.got()[1].json()["attempt"], 1);
}

/// The signal comes while one delivery runs and a claim is on its way: the wait for the end covers both, and
/// what was claimed goes back at once, not after its lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_claim_on_its_way_at_the_stop_goes_back() {
    let s = scene().await;
    let slow = Hook::listen(&[Reply::After(Duration::from_secs(3)), OK]).await;
    s.receiver("slow", &slow).await;
    publish(&s.w, "acme", "{}").await;
    let one = Replica::with(&s.w, settings(), Duration::from_millis(500));
    assert_eq!(one.loops.round().await.unwrap().len(), 1);
    slow.until_hits(1).await;
    let hook = Hook::listen(&[OK]).await;
    s.receiver("garden", &hook).await;
    publish(&s.w, "acme", "{}").await;
    let task = tokio::spawn(one.loops.clone().run());
    while one.core.claims.load(SeqCst) < 2 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    one.stop.send(true).unwrap();
    one.loops.idle().await;
    let ends = one.core.ends.lock().unwrap().clone();
    assert_eq!(ends, [not_called(NotCalled::Stopping), answered(200)]);
    task.await.unwrap();
    assert_eq!((slow.hits(), hook.hits()), (1, 0));
    let next = Replica::new(&s.w);
    assert_eq!(next.round().await, [answered(200), answered(200)]);
    assert_eq!(hook.got()[0].json()["attempt"], 1);
}

/// The content is in no log line of any level, whatever happens to the event.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_content_of_a_delivery_is_in_no_log() {
    watch_logs();
    let s = scene().await;
    let content = format!("{{\"{MARKER}\":\"{MARKER}\"}}");
    let closed = receiver(&s.w, "acme", "closed", "/hook").await;
    let (port, _socket) = held_port();
    let url = format!("http://127.0.0.1:{port}");
    s.w.rt.upstreams.set(closed.app, url);
    for (i, reply) in [OK, Reply::With("500 No"), Reply::Nothing]
        .iter()
        .enumerate()
    {
        let hook = Hook::listen(&[*reply]).await;
        s.receiver(&format!("garden-{i}"), &hook).await;
    }
    publish(&s.w, "acme", &content).await;
    let hasty = Settings {
        connect_limit: Duration::from_millis(300),
        ..settings()
    };
    let replica = Replica::with(&s.w, hasty, Duration::ZERO);
    assert_eq!(replica.round().await.len(), 4);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let lines = LINES.lock().unwrap();
    let leaked: Vec<_> = lines.iter().filter(|l| !l.contains("a control")).collect();
    assert!(leaked.is_empty(), "{leaked:?}");
}

/// A sleeping app is woken, as for a call; a space over its usage cap is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_event_wakes_a_sleeping_app() {
    let c = cold_world(Caps::default()).await;
    let w = &c.w;
    w.seed_with("acme", "shop", &[], SHOP).await.unwrap();
    let seed = receiver(w, "acme", "garden", "/hook").await;
    let identity = WorkloadIdentity {
        tenant: seed.tenant,
        app: seed.app,
        deployment: seed.live,
        environment: Environment::Live,
    };
    c.registry.push(&identity, &image());
    let replica = Replica::new(w);
    publish(w, "acme", "{}").await;
    assert_eq!(replica.round().await, [answered(200)]);
    assert_eq!(c.ports.hits(), 1);
    scaled_to_zero(&c).await;
    c.driver.set_delay(Duration::from_millis(900));
    c.ports.listen_after(Duration::from_millis(400));
    let wakes = c.driver.wakes();
    publish(w, "acme", "{}").await;
    assert_eq!(replica.round().await, [answered(200)]);
    assert_eq!((c.ports.hits(), c.driver.wakes() - wakes), (2, 1));

    // It does not wake in time: the app is not called.
    scaled_to_zero(&c).await;
    c.driver.set_delay(Duration::from_secs(4));
    let hasty = Settings {
        wake_limit: Duration::from_millis(500),
        ..settings()
    };
    publish(w, "acme", "{}").await;
    let replica = Replica::with(w, hasty, Duration::ZERO);
    let starting = not_called(NotCalled::Starting);
    assert_eq!(replica.round().await, [starting]);
    assert_eq!(c.ports.hits(), 2);
}

/// The binding ends while the app wakes: it is awake, and it gets nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_binding_that_ends_during_the_wake_gives_no_request() {
    let c = cold_world(Caps::default()).await;
    let w = &c.w;
    w.seed_with("acme", "shop", &[], SHOP).await.unwrap();
    let seed = receiver(w, "acme", "garden", "/hook").await;
    let identity = WorkloadIdentity {
        tenant: seed.tenant,
        app: seed.app,
        deployment: seed.live,
        environment: Environment::Live,
    };
    c.registry.push(&identity, &image());
    publish(w, "acme", "{}").await;
    assert_eq!(Replica::new(w).round().await, [answered(200)]);
    scaled_to_zero(&c).await;
    // Shorter than the core waits for a wake, so one `start` sees all of it.
    c.driver.set_delay(Duration::from_millis(200));
    publish(w, "acme", "{}").await;
    let svc = EventDelivery::new(&w.state.services);
    let r = svc.claim(1).await.unwrap()[0];
    let wakes = c.driver.wakes();
    let (answer, ()) = tokio::join!(
        async {
            loop {
                match svc.start(&r).await.unwrap() {
                    StartAnswer::Wait { .. } => {}
                    answer => break answer,
                }
            }
        },
        async {
            while c.driver.wakes() == wakes {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            end_bindings(w, &seed).await;
        }
    );
    let no = StartAnswer::No {
        reason: NotCalled::SubscriptionEnded,
    };
    assert_eq!(answer, no);
    assert_eq!(c.ports.hits(), 1);
}

/// The cap of a space counts for events as for visitors: nothing starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_event_never_wakes_a_space_over_its_usage_cap() {
    use ruum_core::usage::caps::{MeterCaps, UsageCaps};
    use ruum_core::usage::{Charged, Meter, UsageEvent, UsageParts, UsageService};
    let c = cold_world(Caps::default()).await;
    let w = &c.w;
    w.seed_with("acme", "shop", &[], SHOP).await.unwrap();
    let seed = receiver(w, "acme", "garden", "/hook").await;
    publish(w, "acme", "{}").await;
    let mut services = w.state.services.clone();
    let claimed = EventDelivery::new(&services).claim(5).await.unwrap();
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
    // The app's state is put back, so the level alone answers.
    services.usage.enforce(ruum_core::now()).await.unwrap();
    services.usage = Arc::new(capped);
    let over = EventDelivery::new(&services);
    let no = StartAnswer::No {
        reason: NotCalled::OverLimit,
    };
    assert_eq!(over.start(&claimed[0]).await.unwrap(), no);
    assert_eq!((c.driver.wakes(), c.ports.hits()), (0, 0));
}
