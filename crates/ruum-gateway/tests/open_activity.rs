//! An app does not sleep while data moves on an open connection, and sleeps when none does (card
//! LR-2), against the T-6 world of `tests/support`: real connections through the gateway, its
//! reports to the core's internal listener, and the memory driver's idle timer.

mod support;

use support::*;

use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use ruum_core::identity::app_sign_in::wire::{ActivityItem, GatewayActivityReport, UpstreamQuery};
use ruum_core::runtime::{InstanceId, InstanceState, RuntimeDriver};
use ruum_testkit::gateway::echo::{WsClient, WsOpen, ws_open};
use ruum_testkit::gateway::{
    self, Access, App, Deployment, Env, GatewayWorld, Req, Tenant, WsEcho,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const T: Duration = Duration::from_secs(20);
/// The idle time of the apps.
const IDLE: Duration = Duration::from_secs(2);
/// The time between two reports.
const EVERY: Duration = Duration::from_millis(400);
/// The time between two pieces of data or two heartbeats.
const BEAT: Duration = Duration::from_millis(400);

async fn world() -> World {
    World::with(Opts {
        app_idle: Some(IDLE),
        activity_every: Some(EVERY),
        ..Opts::default()
    })
    .await
    .unwrap()
}

/// A streaming app: `/events` sends server-sent events, `/comments` only comments (cut in the
/// middle of the line) and empty lines, both without end; `/upload` reads its body whole.
async fn streaming_app() -> String {
    let router = axum::Router::new().fallback(|req: Request| async move {
        let parts: &'static [&'static str] = match req.uri().path() {
            "/events" => &["data: 1\n\n"],
            "/comments" => &[":", " data: 1", "\n\n", ": 2\n\n"],
            "/upload" => {
                let _ = axum::body::to_bytes(req.into_body(), 1 << 20).await;
                return Response::new(Body::from("got"));
            }
            _ => return Response::new(Body::from("app")),
        };
        let stream = futures::stream::unfold(0usize, move |n| async move {
            if n > 0 {
                tokio::time::sleep(BEAT).await;
            }
            let part = bytes::Bytes::from_static(parts[n % parts.len()].as_bytes());
            Some((Ok::<_, std::io::Error>(part), n + 1))
        });
        Response::builder()
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(stream))
            .unwrap()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    url
}

struct Running {
    app: App,
    deployment: Deployment,
    host: String,
    query: UpstreamQuery,
    id: InstanceId,
}

/// A public app with a live version at `upstream`, started by one request.
async fn running(w: &World, tenant: &Tenant, slug: &str, upstream: &str) -> Running {
    let app = w.seed_app(tenant, slug, Access::Public).await.unwrap();
    let d = w
        .seed_node_deployment(&app, Env::Live, upstream)
        .await
        .unwrap();
    w.set_live(&app, &d).await.unwrap();
    let host = format!("{slug}.{}.{APPS_DOMAIN}", tenant.slug);
    let r = gateway::http::send(w.gateway, &Req::get(&host, "/"), T)
        .await
        .unwrap();
    assert_eq!(r.status, 200, "{}", r.text());
    let query = w.query(&d).unwrap();
    let id = w.directory.instance_of(&query).unwrap();
    Running {
        app,
        deployment: d,
        host,
        query,
        id,
    }
}

async fn tenant(w: &World, slug: &str) -> Tenant {
    let t = w.seed_tenant(slug).await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    t
}

async fn state(w: &World, a: &Running) -> InstanceState {
    let st = w.driver.status(a.query.tenant_id, a.id).await.unwrap();
    st.state
}

/// Waits until the instance sleeps.
async fn sleeps(w: &World, a: &Running, limit: Duration) {
    let end = tokio::time::Instant::now() + limit;
    while state(w, a).await != InstanceState::ScaledToZero {
        assert!(tokio::time::Instant::now() < end, "{} is awake", a.host);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn upgrade(host: &str) -> Req {
    Req::get(host, "/ws")
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header("Origin", &format!("https://{host}"))
}

async fn socket(w: &World, host: &str) -> WsClient {
    match ws_open(w.gateway, &upgrade(host), T).await.unwrap() {
        WsOpen::Open(_, c) => c,
        WsOpen::Refused(r) => panic!("expected 101, got {} {}", r.status, r.text()),
    }
}

/// Sends `head`, then `part` every [`BEAT`] while `on`; counts the bytes that come back. The
/// connection stays open until the test ends.
async fn raw(
    w: &World,
    head: String,
    part: &'static [u8],
    on: Arc<AtomicBool>,
) -> Arc<AtomicUsize> {
    let mut s = TcpStream::connect(w.gateway).await.unwrap();
    s.write_all(head.as_bytes()).await.unwrap();
    let (mut rd, mut wr) = s.into_split();
    let got = Arc::new(AtomicUsize::new(0));
    let count = got.clone();
    tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        while let Ok(n) = rd.read(&mut buf).await {
            if n == 0 {
                break;
            }
            count.fetch_add(n, Ordering::SeqCst);
        }
    });
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(BEAT).await;
            if !part.is_empty() && on.load(Ordering::SeqCst) && wr.write_all(part).await.is_err() {
                break;
            }
        }
    });
    got
}

/// The first test of the card: no request comes for three idle times, only data on connections
/// that are open. A WebSocket, an answer that streams and a slow upload keep their apps awake.
/// Pings alone and comments alone do not, and neither does a WebSocket whose data ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn data_on_an_open_connection_keeps_its_app_awake_and_heartbeats_do_not() {
    let w = world().await;
    ruum_gateway::spawn_activity_reporter(w.gw.clone());
    let t = tenant(&w, "acme").await;
    let (echo, streams) = (WsEcho::start().await, streaming_app().await);
    let on = Arc::new(AtomicBool::new(true));
    let get = |a: &Running, path: &str| format!("GET {path} HTTP/1.1\r\nHost: {}\r\n\r\n", a.host);

    let events = running(&w, &t, "events", &streams).await;
    let events_got = raw(&w, get(&events, "/events"), b"", on.clone()).await;
    let upload = running(&w, &t, "upload", &streams).await;
    let head = format!(
        "POST /upload HTTP/1.1\r\nHost: {}\r\nTransfer-Encoding: chunked\r\n\r\n",
        upload.host
    );
    raw(&w, head, b"1\r\nx\r\n", on.clone()).await;
    let comments = running(&w, &t, "comments", &streams).await;
    let comments_got = raw(&w, get(&comments, "/comments"), b"", on.clone()).await;
    let pings = running(&w, &t, "pings", &echo.url).await;
    let head = format!(
        "GET /ws HTTP/1.1\r\nHost: {0}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Origin: https://{0}\r\n\r\n",
        pings.host
    );
    // A masked ping of two bytes.
    let ping = b"\x89\x82\x00\x00\x00\x00hi";
    raw(&w, head, ping, on.clone()).await;
    let chat = running(&w, &t, "chat", &echo.url).await;
    let mut c = socket(&w, &chat.host).await;
    assert_eq!(w.gw.sandboxes.open_sockets(), 2);

    let (starts, since) = (w.driver.starts(), tokio::time::Instant::now());
    let mut n = 0;
    while since.elapsed() < IDLE * 3 {
        n += 1;
        c.send_text(&format!("m{n}")).await.unwrap();
        let f = c.recv(Duration::from_secs(2)).await.unwrap().unwrap();
        assert_eq!(f.text(), format!("m{n}"));
        for a in [&events, &upload, &chat] {
            assert_eq!(state(&w, a).await, InstanceState::Running, "{}", a.host);
        }
        tokio::time::sleep(BEAT).await;
    }
    for a in [&comments, &pings] {
        assert_eq!(
            state(&w, a).await,
            InstanceState::ScaledToZero,
            "{}",
            a.host
        );
    }
    // The heartbeats did reach their connections.
    assert!(events_got.load(Ordering::SeqCst) > 0 && comments_got.load(Ordering::SeqCst) > 200);
    assert_eq!(w.gw.sandboxes.open_sockets(), 2, "both are still open");
    // The WebSocket stays open and moves nothing more: its app sleeps too.
    on.store(false, Ordering::SeqCst);
    sleeps(&w, &chat, IDLE * 2 + EVERY * 2).await;
    sleeps(&w, &upload, IDLE).await;
    assert_eq!(state(&w, &events).await, InstanceState::Running);
    assert_eq!(w.gw.sandboxes.open_sockets(), 2);
    assert_eq!(w.driver.starts(), starts, "a report started an app");
    assert_eq!(w.driver.wakes.load(Ordering::SeqCst), 0);
}

/// Two gateway replicas each report their own connections: an app stays awake when its data
/// moves over one of them, whichever it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_gateway_replica_reports_its_connections() {
    let store = Arc::new(ruum_gateway::reports::MemoryReportStore::default());
    let w = World::with(Opts {
        app_idle: Some(IDLE),
        activity_every: Some(EVERY),
        replica_store: Some(store),
        ..Opts::default()
    })
    .await
    .unwrap();
    let second = w.gw2.clone().unwrap();
    for g in [&w.gw, &second] {
        ruum_gateway::spawn_activity_reporter(g.clone());
    }
    let t = tenant(&w, "acme").await;
    let echo = WsEcho::start().await;
    let chat = running(&w, &t, "chat", &echo.url).await;
    let open = async |addr| match ws_open(addr, &upgrade(&chat.host), T).await.unwrap() {
        WsOpen::Open(_, c) => c,
        WsOpen::Refused(r) => panic!("expected 101, got {}", r.status),
    };
    let mut clients = [open(w.gateway).await, open(w.gateway2.unwrap()).await];
    for c in &mut clients {
        let since = tokio::time::Instant::now();
        while since.elapsed() < IDLE + IDLE / 2 {
            c.send_text("x").await.unwrap();
            tokio::time::sleep(BEAT).await;
            assert_eq!(state(&w, &chat).await, InstanceState::Running);
        }
    }
}

/// What the platform stops on purpose stops, however busy its connections are: an app in the
/// trash and a version that a release replaced. A report for a sleeping app, or with names that
/// do not fit together, changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_keeps_nothing_awake_that_the_platform_stops() {
    let w = world().await;
    let (t, other) = (tenant(&w, "acme").await, tenant(&w, "globex").await);
    let url = streaming_app().await;
    let asleep = running(&w, &t, "asleep", &url).await;
    sleeps(&w, &asleep, IDLE * 2).await;
    let kept = running(&w, &t, "kept", &url).await;
    let trashed = running(&w, &t, "trashed", &url).await;
    let released = running(&w, &t, "released", &url).await;
    let foreign = running(&w, &other, "foreign", &url).await;
    let ctx = w.owner_ctx(trashed.query.tenant_id).unwrap();
    let nodes = &w.state.services.nodes;
    nodes.trash(&ctx, trashed.query.app_id, None).await.unwrap();
    let new = w
        .seed_node_deployment(&released.app, Env::Live, &url)
        .await
        .unwrap();
    w.set_live(&released.app, &new).await.unwrap();
    assert_ne!(new.id, released.deployment.id);
    let items: Vec<ActivityItem> = [
        kept.query.clone(),
        asleep.query.clone(),
        trashed.query.clone(),
        released.query.clone(),
        // Another tenant's app, named by the wrong tenant and by the wrong app.
        UpstreamQuery {
            tenant_id: kept.query.tenant_id,
            ..foreign.query.clone()
        },
        UpstreamQuery {
            app_id: kept.query.app_id,
            ..foreign.query.clone()
        },
    ]
    .into_iter()
    .map(|of| ActivityItem { of, age_secs: 0 })
    .collect();
    let (starts, mut reports) = (w.driver.starts(), 0);
    let since = tokio::time::Instant::now();
    while since.elapsed() < IDLE * 2 {
        let report = GatewayActivityReport {
            items: items.clone(),
        };
        assert!(w.gw.core.inner().report_activity(&report).await.unwrap());
        reports += 1;
        tokio::time::sleep(BEAT / 2).await;
    }
    assert!(reports > 5);
    assert_eq!(state(&w, &kept).await, InstanceState::Running);
    for a in [&asleep, &trashed, &released, &foreign] {
        assert_eq!(
            state(&w, a).await,
            InstanceState::ScaledToZero,
            "{}",
            a.host
        );
    }
    assert_eq!(w.driver.starts(), starts);
    assert_eq!(w.driver.wakes.load(Ordering::SeqCst), 0);
}
