//! The shares of open requests and the limits of connections (card GW-2), against the T-6 world of
//! `tests/support`. A refusal counts only as the gateway's own `503` page, and each has a
//! positive control: the same request passes once a place is free.

mod support;

use support::*;

use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use ruum_gateway::connections::ConnectionConfig;
use ruum_gateway::proxy::ProxyConfig;
use ruum_gateway::sandbox::HoldConfig;
use ruum_testkit::gateway::{self, Access, Env, GatewayWorld, Req, Resp, Tenant};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const T: Duration = Duration::from_secs(20);

/// How many bytes the kernel keeps for one side of the test's own connections, so a test sees the
/// gateway's buffers.
const SMALL: u32 = 64 * 1024;

/// An app that streams: `/hold` sends `open` and never ends; `/flood` sends without end; `/early`
/// answers `early` whole without reading the request's body; anything else answers `app`.
async fn streaming_app() -> (String, Arc<AtomicUsize>) {
    let (url, hits, _) = flooding_app().await;
    (url, hits)
}

/// [`streaming_app`], with the bytes that its `/flood` gave to its connections.
async fn flooding_app() -> (String, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let (hits, sent) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (h, sent_now) = (hits.clone(), sent.clone());
    let router = axum::Router::new().fallback(move |req: Request| {
        h.fetch_add(1, Ordering::SeqCst);
        let sent = sent_now.clone();
        async move {
            let first = |b: &'static [u8]| {
                futures::stream::iter([Ok::<_, std::io::Error>(bytes::Bytes::from_static(b))])
            };
            use futures::StreamExt as _;
            match req.uri().path() {
                "/hold" => Response::new(Body::from_stream(
                    first(b"open").chain(futures::stream::pending()),
                )),
                "/flood" => {
                    Response::new(Body::from_stream(futures::stream::repeat_with(move || {
                        sent.fetch_add(64 * 1024, Ordering::SeqCst);
                        Ok::<_, std::io::Error>(bytes::Bytes::from(vec![b'x'; 64 * 1024]))
                    })))
                }
                "/early" => {
                    // Kept unread, so the connection stays open for the rest of the upload.
                    let body = req.into_body();
                    tokio::spawn(async move {
                        let _body = body;
                        tokio::time::sleep(T).await;
                    });
                    Response::new(Body::from("early"))
                }
                _ => Response::new(Body::from("app")),
            }
        }
    });
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_send_buffer_size(SMALL).unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let listener = socket.listen(128).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (url, hits, sent)
}

/// A public app of `tenant` with a live node22 deployment at `upstream`; its host.
async fn public_app(w: &World, tenant: &Tenant, slug: &str, upstream: &str) -> String {
    let a = w.seed_app(tenant, slug, Access::Public).await.unwrap();
    let d = w
        .seed_node_deployment(&a, Env::Live, upstream)
        .await
        .unwrap();
    w.set_live(&a, &d).await.unwrap();
    format!("{slug}.{}.{APPS_DOMAIN}", tenant.slug)
}

async fn tenant(w: &World, slug: &str) -> Tenant {
    let t = w.seed_tenant(slug).await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    t
}

async fn get(w: &World, host: &str) -> Resp {
    gateway::http::send(w.gateway, &Req::get(host, "/"), T)
        .await
        .expect("the gateway answers")
}

/// Sends `head` and reads until `needle` came.
async fn open(w: &World, head: String, needle: &str) -> TcpStream {
    let mut s = TcpStream::connect(w.gateway).await.unwrap();
    s.write_all(head.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let read = async {
        while !String::from_utf8_lossy(&buf).contains(needle) {
            let mut b = [0u8; 4096];
            let n = s.read(&mut b).await.unwrap();
            assert!(n > 0, "closed: {}", String::from_utf8_lossy(&buf));
            buf.extend_from_slice(&b[..n]);
        }
    };
    tokio::time::timeout(T, read).await.expect("an answer");
    s
}

/// An answer of `host` that stays open.
async fn hold(w: &World, host: &str) -> TcpStream {
    open(
        w,
        format!("GET /hold HTTP/1.1\r\nHost: {host}\r\n\r\n"),
        "open",
    )
    .await
}

/// Waits until `f` gives `want`.
async fn until(what: &str, want: usize, f: impl Fn() -> usize) {
    let end = Instant::now() + T;
    while f() != want {
        assert!(Instant::now() < end, "{what}: {} and not {want}", f());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn busy(r: &Resp) {
    assert_eq!(r.status, 503, "{}", r.text());
    assert!(r.text().contains("This app is busy"), "{}", r.text());
    assert_eq!(r.header("retry-after"), Some("5"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn open_answers_are_counted_per_app_per_tenant_and_in_all() {
    let w = World::with(Opts {
        hold: HoldConfig {
            open_per_app: 2,
            open_per_tenant: 3,
            open_global: 4,
            ..HoldConfig::default()
        },
        ..Opts::default()
    })
    .await
    .unwrap();
    let (url, hits) = streaming_app().await;
    let (acme, globex) = (tenant(&w, "acme").await, tenant(&w, "globex").await);
    let a = public_app(&w, &acme, "garden", &url).await;
    let b = public_app(&w, &acme, "shed", &url).await;
    let c = public_app(&w, &globex, "vault", &url).await;
    let open = || w.gw.sandboxes.open_requests();
    // The app's share: its own answers only, and the refused request never reaches the app.
    let a1 = hold(&w, &a).await;
    let _a2 = hold(&w, &a).await;
    assert_eq!(open(), 2);
    let before = hits.load(Ordering::SeqCst);
    busy(&get(&w, &a).await);
    assert_eq!(hits.load(Ordering::SeqCst), before);
    assert_eq!(get(&w, &b).await.text(), "app");
    // The tenant's share: another tenant still gets in.
    let _b1 = hold(&w, &b).await;
    busy(&get(&w, &b).await);
    assert_eq!(get(&w, &c).await.text(), "app");
    // The global cap.
    until("open requests", 3, open).await;
    let _c1 = hold(&w, &c).await;
    busy(&get(&w, &c).await);
    // A visitor that goes away frees its place, and a whole answer keeps none.
    drop(a1);
    until("open requests", 3, open).await;
    assert_eq!(get(&w, &c).await.text(), "app");
    until("open requests", 3, open).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unfinished_upload_and_a_refused_upgrade_keep_their_places() {
    let w = World::with(Opts {
        hold: HoldConfig {
            open_per_app: 1,
            ws_per_app: 1,
            ..HoldConfig::default()
        },
        proxy: ProxyConfig {
            read_idle: Duration::from_secs(2),
            // The answer can begin during the pause: then the limit from before it counts first.
            upload_idle: Duration::from_secs(2),
            ..ProxyConfig::default()
        },
        ..Opts::default()
    })
    .await
    .unwrap();
    let (url, _) = streaming_app().await;
    let acme = tenant(&w, "acme").await;
    let a = public_app(&w, &acme, "garden", &url).await;
    // The app answered, but the visitor still sends: the place is taken until the upload stalls
    // for `read_idle`.
    let _up = open(
        &w,
        format!("POST /early HTTP/1.1\r\nHost: {a}\r\nContent-Length: 100000\r\n\r\npart"),
        "early",
    )
    .await;
    busy(&get(&w, &a).await);
    until("open requests", 0, || w.gw.sandboxes.open_requests()).await;
    assert_eq!(get(&w, &a).await.text(), "app");
    // An upgrade that the app answers with an endless ordinary answer.
    let head = |path: &str| {
        format!(
            "GET {path} HTTP/1.1\r\nHost: {a}\r\nOrigin: https://{a}\r\nConnection: Upgrade\r\n\
             Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        )
    };
    let up = open(&w, head("/flood"), "200 OK").await;
    assert_eq!(w.gw.sandboxes.open_sockets(), 1);
    let _refused = open(&w, head("/"), "503 Service Unavailable").await;
    drop(up);
    until("open WebSockets", 0, || w.gw.sandboxes.open_sockets()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_visitor_that_does_not_read_loses_its_connection() {
    let w = World::with(Opts {
        connections: ConnectionConfig {
            stall: Duration::from_secs(1),
            ..ConnectionConfig::default()
        },
        ..Opts::default()
    })
    .await
    .unwrap();
    let (url, _) = streaming_app().await;
    let acme = tenant(&w, "acme").await;
    let a = public_app(&w, &acme, "garden", &url).await;
    let open_now = || w.gw.sandboxes.open_requests();
    let get = |path: &str| format!("GET {path} HTTP/1.1\r\nHost: {a}\r\n\r\n");
    // A quiet answer (nothing waits for the visitor) and a slow reader stay.
    let _quiet = open(&w, get("/hold"), "open").await;
    let mut slow = open(&w, get("/flood"), "200 OK").await;
    let _stuck = open(&w, get("/flood"), "200 OK").await;
    assert_eq!(open_now(), 3);
    let end = Instant::now() + Duration::from_secs(4);
    let mut b = vec![0u8; 1 << 20];
    while Instant::now() < end {
        assert!(slow.read(&mut b).await.unwrap() > 0);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    until("open requests", 2, open_now).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connections_are_capped_and_silent_ones_close() {
    let w = World::with(Opts {
        connections: ConnectionConfig {
            most: 2,
            idle: Duration::from_secs(3),
            ..ConnectionConfig::default()
        },
        ..Opts::default()
    })
    .await
    .unwrap();
    let (url, _) = streaming_app().await;
    let acme = tenant(&w, "acme").await;
    let a = public_app(&w, &acme, "garden", &url).await;
    let _held = hold(&w, &a).await;
    let started = Instant::now();
    let mut silent = TcpStream::connect(w.gateway).await.unwrap();
    // Over the cap: closed at once, no answer.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut over = TcpStream::connect(w.gateway).await.unwrap();
    let mut b = [0u8; 16];
    let r = tokio::time::timeout(Duration::from_secs(1), over.read(&mut b)).await;
    assert!(matches!(r, Ok(Ok(0) | Err(_))), "{r:?}");
    // The silent one closes after `idle`, the open answer stays, and the place is free again.
    let r = tokio::time::timeout(T, silent.read(&mut b)).await;
    assert!(matches!(r, Ok(Ok(0) | Err(_))), "{r:?}");
    assert!(started.elapsed() >= Duration::from_secs(2));
    assert_eq!(w.gw.sandboxes.open_requests(), 1);
    assert_eq!(get(&w, &a).await.text(), "app");
}

/// Without bounded socket buffers one answer that nobody reads takes about 7 MiB of the gateway
/// (`examples/open_requests.rs`), and the app sends that much more before it has to wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unread_answer_costs_the_gateway_little_memory() {
    let w = World::new().await.unwrap();
    let (url, _, sent) = flooding_app().await;
    let acme = tenant(&w, "acme").await;
    // The fixed test upstream: a sandbox of this world has a relay with buffers of its own.
    let app = w.seed_app(&acme, "garden", Access::Public).await.unwrap();
    let d = w.seed_deployment(&app, Env::Live, &[], None).await.unwrap();
    w.set_live(&app, &d).await.unwrap();
    w.set_upstream(&d, &url).await.unwrap();
    let a = format!("garden.acme.{APPS_DOMAIN}");
    const N: usize = 4;
    let mut stuck = Vec::new();
    for _ in 0..N {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(SMALL).unwrap();
        let mut s = socket.connect(w.gateway).await.unwrap();
        s.write_all(format!("GET /flood HTTP/1.1\r\nHost: {a}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        // Reading makes the kernel grow the buffers, where it may.
        let mut b = vec![0u8; 64 * 1024];
        let mut read = 0;
        while read < 32 << 20 {
            read += s.read(&mut b).await.unwrap();
        }
        sent.fetch_sub(read, Ordering::SeqCst);
        stuck.push(s);
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    // The buffers of the test's app and visitor, and the app's own (408 KiB of hyper), are in it.
    let each = sent.load(Ordering::SeqCst) / N;
    eprintln!("{each} bytes wait for each visitor");
    assert!(each < 1536 * 1024, "{each} bytes wait for each visitor");
    assert_eq!(w.gw.sandboxes.open_requests(), N);
}

/// A static file on its way takes a place too, until it has gone out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unread_static_file_keeps_its_place() {
    let w = World::with(Opts {
        hold: HoldConfig {
            open_per_app: 1,
            ..HoldConfig::default()
        },
        ..Opts::default()
    })
    .await
    .unwrap();
    let acme = tenant(&w, "acme").await;
    let app = w.seed_app(&acme, "photos", Access::Public).await.unwrap();
    let files = [
        ("index.html".to_string(), b"small".to_vec()),
        ("film.mp4".to_string(), vec![7u8; 24 << 20]),
    ];
    let d = w
        .seed_deployment(&app, Env::Live, &files, None)
        .await
        .unwrap();
    w.set_live(&app, &d).await.unwrap();
    let host = format!("photos.acme.{APPS_DOMAIN}");
    assert_eq!(get(&w, &host).await.text(), "small");
    let open_now = || w.gw.sandboxes.open_requests();
    until("open requests", 0, open_now).await;
    let film = format!("GET /film.mp4 HTTP/1.1\r\nHost: {host}\r\n\r\n");
    let film = open(&w, film, "200 OK").await;
    assert_eq!(open_now(), 1);
    busy(&get(&w, &host).await);
    drop(film);
    until("open requests", 0, open_now).await;
    assert_eq!(get(&w, &host).await.text(), "small");
}

/// One client cannot take the places of the others: an anonymous visitor counts by the address
/// that the edge gives (IPv6 by the `/64`), whatever cookie it sends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_visitor_cannot_take_all_places_of_an_app() {
    let w = World::with(Opts {
        hold: HoldConfig {
            open_per_app: 4,
            open_per_visitor: 2,
            ..HoldConfig::default()
        },
        ..Opts::default()
    })
    .await
    .unwrap();
    let (url, _) = streaming_app().await;
    let acme = tenant(&w, "acme").await;
    let a = public_app(&w, &acme, "garden", &url).await;
    let b = public_app(&w, &acme, "shed", &url).await;
    let from = |host: &str, addr: &str| {
        let req = Req::get(host, "/").header("X-Forwarded-For", addr);
        let gateway = w.gateway;
        async move { gateway::http::send(gateway, &req, T).await.unwrap() }
    };
    let hold_from = |addr: &str| {
        format!("GET /hold HTTP/1.1\r\nHost: {a}\r\nX-Forwarded-For: 192.0.2.1, {addr}\r\n\r\n")
    };
    let _one = open(&w, hold_from("203.0.113.7"), "open").await;
    let _two = open(&w, hold_from("203.0.113.7"), "open").await;
    busy(&from(&a, "203.0.113.7").await);
    // A part of the header that the client chose does not help, and another app is another count.
    busy(&from(&a, "198.51.100.9, 203.0.113.7").await);
    assert_eq!(from(&b, "203.0.113.7").await.text(), "app");
    assert_eq!(from(&a, "203.0.113.8").await.text(), "app");
    let _six = open(&w, hold_from("2001:db8:1:2::1"), "open").await;
    until("open requests", 3, || w.gw.sandboxes.open_requests()).await;
    let _seven = open(&w, hold_from("2001:db8:1:2:ffff::9"), "open").await;
    busy(&from(&a, "2001:db8:1:2::3").await);
}

/// After many answers at once the gateway keeps only a few connections to the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn few_unused_connections_stay_open() {
    const N: usize = 40;
    let w = World::new().await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let alive = Arc::new(AtomicUsize::new(0));
    let all_here = Arc::new(tokio::sync::Barrier::new(N));
    let count = alive.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let (count, all_here) = (count.clone(), all_here.clone());
            tokio::spawn(async move {
                count.fetch_add(1, Ordering::SeqCst);
                let mut b = [0u8; 8192];
                let _ = s.read(&mut b).await;
                all_here.wait().await;
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                    .await;
                while matches!(s.read(&mut b).await, Ok(n) if n > 0) {}
                count.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    let acme = tenant(&w, "acme").await;
    let app = w.seed_app(&acme, "garden", Access::Public).await.unwrap();
    let d = w.seed_deployment(&app, Env::Live, &[], None).await.unwrap();
    w.set_live(&app, &d).await.unwrap();
    w.set_upstream(&d, &url).await.unwrap();
    let host = format!("garden.acme.{APPS_DOMAIN}");
    let answers = futures::future::join_all((0..N).map(|_| get(&w, &host))).await;
    assert!(answers.iter().all(|r| r.text() == "ok"));
    let kept = ruum_gateway::connections::UNUSED_PER_ADDRESS;
    until("kept connections", kept, || alive.load(Ordering::SeqCst)).await;
}

/// The same for upgrades: a real WebSocket, and an upgrade that the app answers with an endless
/// ordinary answer (Kimi review 2, finding 1).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_visitor_cannot_take_all_websockets_of_an_app() {
    let w = World::with(Opts {
        hold: HoldConfig {
            ws_per_app: 4,
            ws_per_visitor: 2,
            ..HoldConfig::default()
        },
        ..Opts::default()
    })
    .await
    .unwrap();
    let (url, _) = streaming_app().await;
    let sockets = gateway::WsEcho::start().await;
    let acme = tenant(&w, "acme").await;
    let plain = public_app(&w, &acme, "garden", &url).await;
    let real = public_app(&w, &acme, "shed", &sockets.url).await;
    for (host, answer) in [(&plain, "200 OK"), (&real, "101 Switching")] {
        let head = |addr: &str| {
            format!(
                "GET /hold HTTP/1.1\r\nHost: {host}\r\nOrigin: https://{host}\r\n\
                 X-Forwarded-For: {addr}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
                 Sec-WebSocket-Version: 13\r\n\
                 Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
            )
        };
        let before = w.gw.sandboxes.open_sockets();
        let _one = open(&w, head("203.0.113.7"), answer).await;
        let _two = open(&w, head("203.0.113.7"), answer).await;
        assert_eq!(w.gw.sandboxes.open_sockets(), before + 2);
        let _refused = open(&w, head("203.0.113.7"), "503 Service Unavailable").await;
        let _other = open(&w, head("203.0.113.8"), answer).await;
        assert_eq!(w.gw.sandboxes.open_sockets(), before + 3);
        drop((_one, _two, _other));
        until("open WebSockets", before, || w.gw.sandboxes.open_sockets()).await;
    }
}
