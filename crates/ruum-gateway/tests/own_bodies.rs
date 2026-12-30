//! The bodies that the gateway reads for itself (card GW-2, review finding 1): an unfinished one
//! ends after a total time, and one client cannot take the connections of every tenant with them.
//! Each refusal has a positive control: the same request passes once the places are free.

mod support;

use support::*;

use ruum_gateway::connections::ConnectionConfig;
use ruum_gateway::own_bodies::{OwnBodyConfig, Share};
use ruum_testkit::gateway::{self, Access, Env, GatewayWorld, Req, Resp};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const T: Duration = Duration::from_secs(20);
const TELEMETRY: &str = "/.ruum/v1/telemetry";
const SESSION: &str = "/.ruum-report/v1/session";
const CALLBACK: &str = "/.ruum/v1/auth/callback";
const REPORTS: &str = "/.ruum-report/v1/reports";
const ONE: &str = "203.0.113.7";

/// `share` for every kind of body.
fn config(share: Share) -> OwnBodyConfig {
    OwnBodyConfig {
        telemetry: share,
        session: share,
        report: share,
        sign_in: share,
    }
}

/// Shares that no test reaches.
fn wide() -> Share {
    Share {
        per_address: 100,
        per_tenant: 100,
        global: 100,
        time: T,
        bytes: usize::MAX,
    }
}

async fn world(share: Share, most: usize) -> World {
    world_of(config(share), most).await
}

async fn world_of(own_bodies: OwnBodyConfig, most: usize) -> World {
    World::with(Opts {
        own_bodies,
        connections: ConnectionConfig {
            most,
            ..ConnectionConfig::default()
        },
        ..Opts::default()
    })
    .await
    .unwrap()
}

/// A public static app of a new tenant; its host.
async fn public_app(w: &World, tenant: &str) -> String {
    let t = w.seed_tenant(tenant).await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, "garden", Access::Public).await.unwrap();
    let files = gateway::files(&[("index.html", b"hi")]);
    let d = w
        .seed_deployment(&a, Env::Live, &files, None)
        .await
        .unwrap();
    w.set_live(&a, &d).await.unwrap();
    format!("garden.{tenant}.{APPS_DOMAIN}")
}

/// Starts a body of 1000 bytes from `addr` and sends one byte of it.
async fn start(w: &World, host: &str, path: &str, addr: &str) -> TcpStream {
    let mut s = TcpStream::connect(w.gateway).await.unwrap();
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}\r\nX-Forwarded-For: {addr}\r\n\
         Content-Type: application/json\r\nContent-Length: 1000\r\n\r\n{{"
    );
    s.write_all(head.as_bytes()).await.unwrap();
    s
}

/// Everything until the gateway closes the connection.
async fn rest(s: &mut TcpStream) -> String {
    let mut all = Vec::new();
    let mut b = [0u8; 4096];
    loop {
        match tokio::time::timeout(T, s.read(&mut b))
            .await
            .expect("closed")
        {
            Ok(0) | Err(_) => return String::from_utf8_lossy(&all).into_owned(),
            Ok(n) => all.extend_from_slice(&b[..n]),
        }
    }
}

async fn until_open(w: &World, want: usize) {
    let end = Instant::now() + T;
    while w.gw.own_bodies.open() != want {
        let open = w.gw.own_bodies.open();
        assert!(Instant::now() < end, "{open} open bodies and not {want}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// How long a new connection waits for the place of one that ended. The gateway frees a place a
/// moment after its client has the answer, so with one place left the next connection can come too
/// early and is closed. Far below [`T`], after which the unfinished bodies would end by themselves:
/// a gateway whose places are all taken by them still fails the test.
const FREED: Duration = Duration::from_secs(5);

async fn send(w: &World, req: Req, addr: &str) -> Resp {
    let req = req.header("X-Forwarded-For", addr);
    let end = Instant::now() + FREED;
    loop {
        match gateway::http::send(w.gateway, &req, T).await {
            Ok(answer) => return answer,
            Err(e) if Instant::now() > end => panic!("the gateway does not answer: {e}"),
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    }
}

/// The answer to an unfinished body that the gateway refuses at once.
async fn refused(w: &World, host: &str, path: &str) -> String {
    let end = Instant::now() + FREED;
    loop {
        let answer = rest(&mut start(w, host, path, ONE).await).await;
        if !answer.is_empty() || Instant::now() > end {
            return answer;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A whole telemetry batch without events.
async fn batch(w: &World, host: &str, addr: &str) -> u16 {
    let req = Req::post(host, TELEMETRY).json(&serde_json::json!({ "events": [] }));
    send(w, req, addr).await.status
}

/// A whole request for a report session with a code that nobody made.
async fn session(w: &World, addr: &str) -> Resp {
    let body = serde_json::json!({ "code": "none", "state": "none" });
    send(w, Req::post(PLATFORM_HOST, SESSION).json(&body), addr).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unfinished_body_ends_after_its_time_and_frees_its_connection() {
    let time = Duration::from_secs(3);
    let w = world(Share { time, ..wide() }, 3).await;
    let host = public_app(&w, "acme").await;
    let started = Instant::now();
    let mut silent = start(&w, &host, TELEMETRY, ONE).await;
    let mut session_body = start(&w, PLATFORM_HOST, SESSION, ONE).await;
    // A byte now and then does not start the time again.
    let slow = start(&w, &host, TELEMETRY, ONE).await;
    let (mut slow, mut slow_out) = slow.into_split();
    let drip = tokio::spawn(async move {
        while slow_out.write_all(b" ").await.is_ok() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    until_open(&w, 3).await;
    // They hold every connection of this gateway: the next one is closed at once.
    let mut over = TcpStream::connect(w.gateway).await.unwrap();
    assert_eq!(rest(&mut over).await, "");
    let answer = rest(&mut silent).await;
    assert!(answer.starts_with("HTTP/1.1 408"), "{answer}");
    assert!(started.elapsed() >= time - Duration::from_millis(200));
    let answer = rest(&mut session_body).await;
    assert!(answer.starts_with("HTTP/1.1 408"), "{answer}");
    assert!(answer.contains("request_timeout"), "{answer}");
    let mut b = [0u8; 12];
    let r = tokio::time::timeout(Duration::from_secs(5), slow.read_exact(&mut b)).await;
    r.expect("the slow body ends too").unwrap();
    assert_eq!(&b, b"HTTP/1.1 408");
    drop(slow);
    drip.abort();
    // The places and the connections are free again.
    until_open(&w, 0).await;
    let get = send(&w, Req::get(&host, "/"), ONE).await;
    assert_eq!(get.text(), "hi");
    assert_eq!(batch(&w, &host, ONE).await, 202);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_address_cannot_take_the_connections_of_every_tenant() {
    let share = Share {
        per_address: 2,
        ..wide()
    };
    // Two places for each of the three kinds below, and room for one more connection.
    let w = world(share, 7).await;
    let host = public_app(&w, "acme").await;
    let other = public_app(&w, "globex").await;
    let mut stuck = Vec::new();
    for (host, path) in [
        (host.as_str(), TELEMETRY),
        (host.as_str(), CALLBACK),
        (PLATFORM_HOST, SESSION),
    ] {
        let before = w.gw.own_bodies.open();
        stuck.push(start(&w, host, path, ONE).await);
        stuck.push(start(&w, host, path, ONE).await);
        until_open(&w, before + 2).await;
        // The refusal comes before the body ends, and closes the connection.
        for _ in 0..4 {
            let answer = refused(&w, host, path).await;
            assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
            assert!(answer.contains("retry-after: 5"), "{answer}");
        }
        assert_eq!(w.gw.own_bodies.open(), before + 2);
    }
    assert_eq!(batch(&w, &host, ONE).await, 503);
    assert_eq!(session(&w, ONE).await.status, 503);
    // Requests to apps, another app's telemetry, and other addresses still pass.
    assert_eq!(send(&w, Req::get(&other, "/"), ONE).await.text(), "hi");
    assert_eq!(batch(&w, &other, ONE).await, 202);
    assert_eq!(batch(&w, &host, "203.0.113.8").await, 202);
    assert_eq!(session(&w, "203.0.113.8").await.status, 400);
    // Reports have places of their own; without a session the body is not read.
    let answer = refused(&w, PLATFORM_HOST, REPORTS).await;
    assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
    // A client that goes away frees its places.
    drop(stuck);
    until_open(&w, 0).await;
    assert_eq!(batch(&w, &host, ONE).await, 202);
    assert_eq!(session(&w, ONE).await.status, 400);
}

/// The platform's post with a code that nobody made: the gateway only carries it over (`303`).
async fn sign_in(w: &World, host: &str, addr: &str) -> u16 {
    let form = format!("code={}&state=abc", "A".repeat(43));
    send(w, Req::post(host, CALLBACK).body(form), addr)
        .await
        .status
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_address_cannot_stop_the_sign_in_of_many_apps() {
    // The product's numbers, with a time that does not end during the test.
    let share = Share {
        time: T,
        ..OwnBodyConfig::default().sign_in
    };
    let w = world(share, 1000).await;
    let mut hosts = Vec::new();
    for tenant in ["acme", "globex"] {
        let t = w.seed_tenant(tenant).await.unwrap();
        for app in ["garden", "shop"] {
            // Not a public app: the callback comes before the access check.
            let a = w.seed_app(&t, app, Access::Platform).await.unwrap();
            let files = gateway::files(&[("index.html", b"hi")]);
            let d = w
                .seed_deployment(&a, Env::Live, &files, None)
                .await
                .unwrap();
            w.set_live(&a, &d).await.unwrap();
            hosts.push(format!("{app}.{tenant}.{APPS_DOMAIN}"));
        }
    }
    let mut stuck = Vec::new();
    for n in 0..share.per_address {
        stuck.push(start(&w, &hosts[n % hosts.len()], CALLBACK, ONE).await);
        until_open(&w, n + 1).await;
    }
    for host in &hosts {
        let answer = rest(&mut start(&w, host, CALLBACK, ONE).await).await;
        assert!(answer.starts_with("HTTP/1.1 503"), "{host}: {answer}");
        assert_eq!(sign_in(&w, host, "203.0.113.8").await, 303, "{host}");
    }
    assert_eq!(w.gw.own_bodies.open(), share.per_address);
    drop(stuck);
    until_open(&w, 0).await;
    assert_eq!(sign_in(&w, &hosts[0], ONE).await, 303);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn telemetry_bodies_are_counted_per_tenant_and_in_all() {
    let share = Share {
        per_tenant: 2,
        global: 3,
        ..wide()
    };
    let w = world(share, 100).await;
    let hosts = [
        public_app(&w, "acme").await,
        public_app(&w, "globex").await,
        public_app(&w, "initech").await,
    ];
    let _a = start(&w, &hosts[0], TELEMETRY, "203.0.113.1").await;
    let _b = start(&w, &hosts[0], TELEMETRY, "203.0.113.2").await;
    until_open(&w, 2).await;
    assert_eq!(batch(&w, &hosts[0], "203.0.113.3").await, 503);
    assert_eq!(batch(&w, &hosts[1], "203.0.113.3").await, 202);
    until_open(&w, 2).await;
    let c = start(&w, &hosts[1], TELEMETRY, "203.0.113.3").await;
    until_open(&w, 3).await;
    assert_eq!(batch(&w, &hosts[2], "203.0.113.4").await, 503);
    // The report origin has places of its own.
    assert_eq!(session(&w, "203.0.113.4").await.status, 400);
    drop(c);
    until_open(&w, 2).await;
    assert_eq!(batch(&w, &hosts[2], "203.0.113.4").await, 202);
}

/// An office has one address: its people send their batches from several apps, and all pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hundred_people_behind_one_address_send_their_batches() {
    let w = std::sync::Arc::new(world_of(OwnBodyConfig::default(), 1000).await);
    let hosts = [public_app(&w, "acme").await, public_app(&w, "globex").await];
    let mut people = tokio::task::JoinSet::new();
    for n in 0..100 {
        let (w, host) = (w.clone(), hosts[n % 2].clone());
        people.spawn(async move {
            // 50 batches a second; 100 open pages send about 20.
            tokio::time::sleep(Duration::from_millis(20 * n as u64)).await;
            batch(&w, &host, ONE).await
        });
    }
    while let Some(status) = people.join_next().await {
        assert_eq!(status.unwrap(), 202);
    }
    assert_eq!(w.gw.own_bodies.open(), 0);
}
