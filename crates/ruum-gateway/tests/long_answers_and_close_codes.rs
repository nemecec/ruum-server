//! Recheck of long HTTP answers and WebSocket close codes (card LR-3, finding F-2), against the
//! T-6 world of `tests/support` and a counted core. The rules of a silent core are in
//! `ruum_gateway`'s `recheck`.

mod support;

use support::*;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::Request;
use axum::response::Response;
use ruum_core::gateway_invalidations::NewInvalidation;
use ruum_core::identity::app_sign_in::AppEnv;
use ruum_core::identity::app_sign_in::wire::{
    AgentAnswer, AgentRequest, DeploymentInfo, DeploymentQuery, EndSessionRequest, PartnerKeyInfo,
    PartnerKeyQuery, RedeemRequest, RedeemResponse, SessionInfo, SessionRequest,
};
use ruum_core::runtime::SecretValue;
use ruum_core::telemetry::source::BrowserSourceAuthenticator;
use ruum_core::{NodeId, TenantId};
use ruum_gateway::core_api::{CHECK_TTL, CoreApi, CoreResult, HttpCore};
use ruum_gateway::host::{MemoryHostLookup, Resolved, parse};
use ruum_gateway::invalidations::Changes;
use ruum_gateway::proxy::ProxyConfig;
use ruum_gateway::sandbox::HoldConfig;
use ruum_gateway::static_files::NoSiteFiles;
use ruum_gateway::token::UserTokenSigner;
use ruum_gateway::{Config, Gateway};
use ruum_testkit::gateway::echo::{WsClient, WsFrame, WsOpen, websocket_accept, ws_open};
use ruum_testkit::gateway::{
    self, Access, App, Deployment, Env, GatewayWorld, Relation, Req, Resp, User, WsEcho,
};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

const T: Duration = Duration::from_secs(20);
const FILE_PART: bytes::Bytes = bytes::Bytes::from_static(&[b'f'; 1000]);

async fn send(w: &World, req: Req) -> Resp {
    gateway::http::send(w.gateway, &req, T)
        .await
        .expect("the gateway answers")
}

/// The app session cookie of `user` on `host`, through the gateway's real code flow.
async fn session(w: &World, user: &User, host: &str) -> String {
    let (target, nonce) = code_for(w, user, host).await;
    let cb = w
        .gateway_get(host, &target, Some(&format!("__Host-ruum_auth={nonce}")))
        .await
        .unwrap();
    format!(
        "__Host-ruum_app={}",
        cookie_value(&cb, "__Host-ruum_app").expect("a session")
    )
}

fn upgrade(host: &str, path: &str) -> Req {
    Req::get(host, path)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header("Origin", &format!("https://{host}"))
}

async fn open_ws(addr: SocketAddr, req: Req) -> WsClient {
    match ws_open(addr, &req, T).await.unwrap() {
        WsOpen::Open(_, c) => c,
        WsOpen::Refused(r) => panic!("expected 101, got {} {}", r.status, r.text()),
    }
}

async fn echoes(c: &mut WsClient, text: &str) -> bool {
    if c.send_text(text).await.is_err() {
        return false;
    }
    matches!(
        c.recv(Duration::from_secs(2)).await,
        Ok(Some(f)) if f.opcode == 1 && f.text() == text
    )
}

/// Waits for a WebSocket close frame within `bound` and returns `(frame, elapsed)`.
async fn recv_close(
    c: &mut WsClient,
    since: Instant,
    bound: Duration,
) -> Option<(WsFrame, Duration)> {
    while since.elapsed() < bound {
        let left = bound.saturating_sub(since.elapsed());
        match c.recv(left.min(Duration::from_millis(500))).await {
            Ok(Some(f)) if f.opcode == 8 => return Some((f, since.elapsed())),
            Ok(Some(_)) => {}
            Ok(None) => return None,
            Err(_) => {}
        }
    }
    None
}

/// A streaming app: `/stream` emits `{label}-N\n` every 200 ms forever; `/quiet` emits `open\n`
/// and waits forever; anything else replies with `label`.
async fn streaming_app(label: &'static str) -> String {
    let router = axum::Router::new().fallback(move |req: Request| async move {
        use futures::StreamExt as _;
        match req.uri().path() {
            "/stream" => {
                let stream = futures::stream::unfold(0u64, move |n| async move {
                    if n > 0 {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                    let chunk = bytes::Bytes::from(format!("{label}-{n}\n"));
                    Some((Ok::<_, std::io::Error>(chunk), n + 1))
                });
                Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(stream))
                    .unwrap()
            }
            "/quiet" => {
                let first =
                    futures::stream::iter([Ok::<_, std::io::Error>(bytes::Bytes::from("open\n"))]);
                Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(first.chain(futures::stream::pending())))
                    .unwrap()
            }
            // A file that says its length, or not, and takes a minute.
            path @ ("/file" | "/file-with-length") => {
                let stream = futures::stream::unfold(0u32, |n| async move {
                    if n > 0 {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    (n < 600).then(|| (Ok::<_, std::io::Error>(FILE_PART), n + 1))
                });
                let r = Response::builder().header("content-type", "application/octet-stream");
                let r = match path {
                    "/file" => r,
                    _ => r.header("content-length", 600 * FILE_PART.len()),
                };
                r.body(Body::from_stream(stream)).unwrap()
            }
            // More than the buffers on the way hold, as fast as the visitor takes it.
            "/flood" => Response::new(Body::from_stream(futures::stream::repeat_with(|| {
                Ok::<_, std::io::Error>(FILE_PART)
            }))),
            // An app that holds the request before it answers.
            "/late" => {
                tokio::time::sleep(Duration::from_secs(1)).await;
                Response::new(Body::from("late news"))
            }
            "/later" => {
                tokio::time::sleep(Duration::from_secs(3)).await;
                Response::new(Body::from("late news"))
            }
            _ => Response::new(Body::from(label)),
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    url
}

/// Opens an HTTP/1.1 streaming request and reads until `needle` arrives (verifying `200 OK`).
async fn open_stream(
    addr: SocketAddr,
    host: &str,
    path: &str,
    cookie: Option<&str>,
    needle: &str,
) -> (TcpStream, Vec<u8>) {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let cookie_line = cookie.map_or_else(String::new, |c| format!("Cookie: {c}\r\n"));
    let head =
        format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n{cookie_line}Connection: close\r\n\r\n");
    s.write_all(head.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let deadline = Instant::now() + T;
    while !String::from_utf8_lossy(&buf).contains(needle) {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "timed out waiting for {needle:?}");
        let mut chunk = [0u8; 4096];
        let n = tokio::time::timeout(left, s.read(&mut chunk))
            .await
            .expect("read timeout")
            .unwrap();
        assert!(
            n > 0,
            "closed before {needle:?}: {}",
            String::from_utf8_lossy(&buf)
        );
        buf.extend_from_slice(&chunk[..n]);
    }
    assert!(
        buf.starts_with(b"HTTP/1.1 200 "),
        "{}",
        String::from_utf8_lossy(&buf)
    );
    (s, buf)
}

/// Waits until a streaming HTTP connection closes; returns `(elapsed, received_bytes)` if closed
/// within `bound`.
async fn stream_closed_within(
    s: &mut TcpStream,
    since: Instant,
    bound: Duration,
) -> Option<(Duration, Vec<u8>)> {
    let mut seen = Vec::new();
    let mut chunk = [0u8; 4096];
    while since.elapsed() < bound {
        let left = bound.saturating_sub(since.elapsed());
        match tokio::time::timeout(left, s.read(&mut chunk)).await {
            Ok(Ok(0)) | Ok(Err(_)) => return Some((since.elapsed(), seen)),
            Ok(Ok(n)) => seen.extend_from_slice(&chunk[..n]),
            Err(_) => return None,
        }
    }
    None
}

/// Reads from an active streaming HTTP connection for `duration`, asserting it keeps producing
/// bytes and does not close.
async fn assert_stream_keeps_going(s: &mut TcpStream, duration: Duration, label: &str) {
    let end = Instant::now() + duration;
    let mut chunk = [0u8; 4096];
    let mut bytes = 0usize;
    while Instant::now() < end {
        let n = tokio::time::timeout(Duration::from_secs(2), s.read(&mut chunk))
            .await
            .unwrap_or_else(|_| panic!("{label}: stalled"))
            .unwrap_or_else(|e| panic!("{label}: read error: {e}"));
        assert!(n > 0, "{label}: closed unexpectedly after {bytes} bytes");
        bytes += n;
    }
    assert!(bytes > 0, "{label}: received no bytes");
}

async fn until(what: &str, want: usize, f: impl Fn() -> usize) {
    let end = Instant::now() + T;
    while f() != want {
        assert!(Instant::now() < end, "{what}: {} != {want}", f());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Card LR-3 ("Done when" 1): a stream of a person whose role is removed ends within 5 s (both an
/// actively chunking stream and a quiet SSE stream), its open request slot is freed, and another
/// person's stream keeps going over the same time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_role_ends_an_open_stream_within_5_seconds() {
    let w = World::new().await.unwrap();
    let app_url = streaming_app("live").await;
    let t = w.seed_tenant("acme").await.unwrap();
    let a: App = w.seed_app(&t, "garden", Access::Platform).await.unwrap();
    let d = w
        .seed_node_deployment(&a, Env::Live, &app_url)
        .await
        .unwrap();
    w.set_live(&a, &d).await.unwrap();
    let kept = w.seed_user(&t, "kept").await.unwrap();
    let lost = w.seed_user(&t, "lost").await.unwrap();
    let member = Relation::Role("member".into());
    w.grant(&kept, &a, &member).await.unwrap();
    w.grant(&lost, &a, &member).await.unwrap();
    let host = format!("garden.acme.{APPS_DOMAIN}");
    let kept_cookie = session(&w, &kept, &host).await;
    let lost_cookie = session(&w, &lost, &host).await;

    let (mut kept_s, _) =
        open_stream(w.gateway, &host, "/stream", Some(&kept_cookie), "live-0").await;
    let (mut lost_active, _) =
        open_stream(w.gateway, &host, "/stream", Some(&lost_cookie), "live-0").await;
    let (mut lost_quiet, _) =
        open_stream(w.gateway, &host, "/quiet", Some(&lost_cookie), "open").await;
    assert_eq!(w.gw.sandboxes.open_requests(), 3);

    w.revoke(&lost, &a, &member).await.unwrap();
    let since = Instant::now();
    let bound = Duration::from_secs(5) + gateway::POLL_ALLOWANCE;

    let (active_res, quiet_res) = tokio::join!(
        stream_closed_within(&mut lost_active, since, bound),
        stream_closed_within(&mut lost_quiet, since, bound),
    );
    let (active_took, active_tail) =
        active_res.expect("the active stream stayed open after the role was removed");
    let (quiet_took, quiet_tail) =
        quiet_res.expect("the quiet stream stayed open after the role was removed");
    assert!(active_took <= bound, "active: {active_took:?}");
    assert!(quiet_took <= bound, "quiet: {quiet_took:?}");
    // Cut mid-stream: never terminated cleanly with the zero-length final chunk.
    assert!(!active_tail.ends_with(b"0\r\n\r\n"));
    assert!(!quiet_tail.ends_with(b"0\r\n\r\n"));
    until("open requests", 1, || w.gw.sandboxes.open_requests()).await;

    // Positive control: the other person's stream keeps going over the same time.
    assert_stream_keeps_going(&mut kept_s, Duration::from_secs(6), "kept stream").await;
}

/// The end of a download as a client sees it: the bytes, and whether it says that all arrived.
async fn download(url: &str, client: &reqwest::Client, cookie: &str) -> (usize, bool) {
    let mut r = client
        .get(url)
        .header("cookie", cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let mut got = 0;
    loop {
        match r.chunk().await {
            Ok(Some(c)) => got += c.len(),
            Ok(None) => return (got, true),
            Err(_) => return (got, false),
        }
    }
}

/// An app with a member, on a gateway that rechecks soon.
async fn soon() -> (World, App, User, String, String) {
    let w = World::with(Opts {
        proxy: ProxyConfig {
            answer_recheck_after: Duration::from_millis(500),
            ws_recheck: Duration::from_millis(250),
            ..ProxyConfig::default()
        },
        ..Opts::default()
    })
    .await
    .unwrap();
    let url = streaming_app("live").await;
    let t = w.seed_tenant("acme").await.unwrap();
    let a = w.seed_app(&t, "garden", Access::Platform).await.unwrap();
    let d = w.seed_node_deployment(&a, Env::Live, &url).await.unwrap();
    w.set_live(&a, &d).await.unwrap();
    let user = w.seed_user(&t, "mari").await.unwrap();
    let member = Relation::Role("member".into());
    w.grant(&user, &a, &member).await.unwrap();
    let host = format!("garden.acme.{APPS_DOMAIN}");
    let cookie = session(&w, &user, &host).await;
    (w, a, user, host, cookie)
}

/// A download that is cut is broken for the client, never a complete file: with the app's
/// `Content-Length` and without, straight from the gateway (HTTP/1.1).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cut_download_never_looks_complete() {
    let (w, a, user, host, cookie) = soon().await;
    let client = reqwest::Client::builder()
        .resolve(&host, w.gateway)
        .build()
        .unwrap();
    let port = w.gateway.port();
    let cut = |path: &'static str| {
        let (url, client, cookie) = (
            format!("http://{host}:{port}{path}"),
            client.clone(),
            cookie.clone(),
        );
        tokio::spawn(async move { download(&url, &client, &cookie).await })
    };
    let downloads = [cut("/file"), cut("/file-with-length")];
    tokio::time::sleep(Duration::from_secs(2)).await;
    w.revoke(&user, &a, &Relation::Role("member".into()))
        .await
        .unwrap();
    for d in downloads {
        let (got, complete) = d.await.unwrap();
        assert!(got > 0 && got < 600 * FILE_PART.len(), "{got}");
        assert!(
            !complete,
            "a cut download looked complete after {got} bytes"
        );
    }
}

/// A visitor that does not read loses its answer and its place too: hyper asks nothing of the body
/// while it waits for the visitor.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_right_ends_an_answer_that_nobody_reads() {
    let (w, a, user, host, cookie) = soon().await;
    let mut s = TcpStream::connect(w.gateway).await.unwrap();
    // The second request is of somebody else: the edge shares its connections. It waits until the
    // first answer has ended, so it changes nothing.
    let requests = format!(
        "GET /flood HTTP/1.1\r\nHost: {host}\r\nCookie: {cookie}\r\n\r\n\
         GET / HTTP/1.1\r\nHost: {host}\r\n\r\n"
    );
    s.write_all(requests.as_bytes()).await.unwrap();
    until("open requests", 1, || w.gw.sandboxes.open_requests()).await;
    // Its buffers are full by then, and a reader that only waits keeps its place.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(w.gw.sandboxes.open_requests(), 1);
    w.revoke(&user, &a, &Relation::Role("member".into()))
        .await
        .unwrap();
    let lost = Instant::now();
    until("open requests", 0, || w.gw.sandboxes.open_requests()).await;
    assert!(
        lost.elapsed() < Duration::from_secs(5),
        "{:?}",
        lost.elapsed()
    );
    // What was on its way comes, and then a broken end.
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(T, s.read_to_end(&mut rest))
        .await
        .expect("the connection is still open");
    assert!(!rest.ends_with(b"0\r\n\r\n"));
}

/// The same behind Caddy, the edge of Ruum, where browsers speak HTTP/2. Needs Docker with the host
/// network (the build server):
/// `cargo test -p ruum-gateway --test long_answers_and_close_codes behind_caddy -- --ignored`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker"]
async fn a_cut_download_never_looks_complete_behind_caddy() {
    struct Caddy(String);
    impl Drop for Caddy {
        fn drop(&mut self) {
            let _ = std::process::Command::new("docker")
                .args(["rm", "-f", &self.0])
                .output();
        }
    }
    let (w, a, user, host, cookie) = soon().await;
    let port = listen().await.local_addr().unwrap().port();
    let dir = std::env::temp_dir().join(format!("lr3-caddy-{}", Uuid::now_v7().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("Caddyfile");
    std::fs::write(
        &file,
        format!(
            "{{\n\tadmin off\n\tskip_install_trust\n\tauto_https disable_redirects\n}}\n\
             https://{host}:{port} {{\n\ttls internal\n\treverse_proxy {}\n}}\n",
            w.gateway
        ),
    )
    .unwrap();
    let versions = include_str!("../../../deploy/staging/versions.env");
    let version = versions
        .lines()
        .find_map(|l| l.strip_prefix("CADDY_VERSION="))
        .unwrap()
        .trim_matches('"');
    let caddy = Caddy(format!("lr3-caddy-{}", Uuid::now_v7().simple()));
    let started = std::process::Command::new("docker")
        .args(["run", "-d", "--network", "host", "--name", &caddy.0, "-v"])
        .arg(format!("{}:/etc/caddy/Caddyfile:ro", file.display()))
        .arg(format!("caddy:{version}-alpine"))
        .output()
        .unwrap();
    assert!(started.status.success(), "{started:?}");

    let builder = || {
        reqwest::Client::builder()
            .tls_danger_accept_invalid_certs(true)
            .resolve(&host, SocketAddr::from(([127, 0, 0, 1], port)))
    };
    let clients = [
        (http::Version::HTTP_2, builder().build().unwrap()),
        (
            http::Version::HTTP_11,
            builder().http1_only().build().unwrap(),
        ),
    ];
    let mut downloads = Vec::new();
    for (version, client) in clients {
        let base = format!("https://{host}:{port}");
        let end = Instant::now() + T;
        let r = loop {
            match client.get(&base).header("cookie", &cookie).send().await {
                Ok(r) => break r,
                Err(e) => assert!(Instant::now() < end, "{e:?}"),
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        assert_eq!((r.status().as_u16(), r.version()), (200, version));
        for path in ["/file", "/file-with-length"] {
            let (url, client, cookie) = (format!("{base}{path}"), client.clone(), cookie.clone());
            let d = tokio::spawn(async move { download(&url, &client, &cookie).await });
            downloads.push((format!("{version:?} {path}"), d));
        }
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    w.revoke(&user, &a, &Relation::Role("member".into()))
        .await
        .unwrap();
    for (what, d) in downloads {
        let (got, complete) = d.await.unwrap();
        println!("{what}: {got} bytes, complete: {complete}");
        assert!(got > 0 && got < 600 * FILE_PART.len(), "{what}: {got}");
        assert!(!complete, "{what}: looked complete after {got} bytes");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// An app that holds a request for long: a right that is gone when it answers gets nothing of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_answer_is_checked_before_it_goes_out() {
    let (w, a, user, host, cookie) = soon().await;
    let get = || send(&w, Req::get(&host, "/late").header("Cookie", &cookie));
    let r = get().await;
    assert_eq!((r.status, r.text().as_str()), (200, "late news"));
    let lose = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        w.revoke(&user, &a, &Relation::Role("member".into()))
            .await
            .unwrap();
        w.gw.drop_all();
    };
    let (r, ()) = tokio::join!(get(), lose);
    assert_eq!(r.status, 403, "{}", r.text());
    assert!(!r.text().contains("late news"));
}

/// The time that the gateway itself holds a request counts too: the app sleeps, or runs and does not
/// listen yet (then the request is sent twice). It answers at once when it is there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_right_that_ends_while_the_app_wakes_gets_nothing_of_it() {
    for listens_late in [false, true] {
        let (w, a, user, host, cookie) = soon().await;
        let url = streaming_app("live").await;
        let d = w.seed_node_deployment(&a, Env::Live, &url).await.unwrap();
        w.set_live(&a, &d).await.unwrap();
        w.gw.drop_all();
        let get = || send(&w, Req::get(&host, "/").header("Cookie", &cookie));
        let sleep = async || {
            assert_eq!(get().await.status, 200);
            w.stop_instance(&d).await.unwrap();
            let slow = Duration::from_secs(2);
            if listens_late {
                w.instances.set_listen_delay(slow);
            } else {
                w.driver.set_delay(slow);
            }
        };
        sleep().await;
        // With the right: the slow start is over, and the answer comes.
        let from = Instant::now();
        let r = get().await;
        assert_eq!((r.status, r.text().as_str()), (200, "live"));
        assert!(from.elapsed() >= Duration::from_secs(1), "no slow start");
        sleep().await;
        let lose = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            w.revoke(&user, &a, &Relation::Role("member".into()))
                .await
                .unwrap();
            w.gw.drop_all();
        };
        let from = Instant::now();
        let (r, ()) = tokio::join!(get(), lose);
        assert!(from.elapsed() >= Duration::from_secs(1), "no slow start");
        assert_eq!(r.status, 403, "listens late: {listens_late}: {}", r.text());
    }
}

/// An app that takes long to accept a WebSocket: a right that is gone by then gets no `101` and no
/// frame.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_websocket_is_checked_before_it_opens() {
    let (w, a, user, host, cookie) = soon().await;
    let url = raw_close_server(Arc::new(tokio::sync::Notify::new())).await;
    let d = w.seed_node_deployment(&a, Env::Live, &url).await.unwrap();
    w.set_live(&a, &d).await.unwrap();
    w.gw.drop_all();
    let ask = || upgrade(&host, "/late-hello").header("Cookie", &cookie);
    let mut c = open_ws(w.gateway, ask()).await;
    let frame = c.recv(Duration::from_secs(2)).await.unwrap().unwrap();
    assert_eq!(frame.text(), "hello");
    // Read raw: the gateway keeps the connection of a refusal open.
    let answer = async {
        let mut s = TcpStream::connect(w.gateway).await.unwrap();
        let mut head = format!("GET /late-hello HTTP/1.1\r\nHost: {host}\r\n");
        for (name, value) in ask().headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        s.write_all(format!("{head}\r\n").as_bytes()).await.unwrap();
        let mut got = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(4), s.read_to_end(&mut got)).await;
        String::from_utf8_lossy(&got).into_owned()
    };
    let lose = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        w.revoke(&user, &a, &Relation::Role("member".into()))
            .await
            .unwrap();
        w.gw.drop_all();
    };
    let (answer, ()) = tokio::join!(answer, lose);
    assert!(answer.starts_with("HTTP/1.1 403 "), "{answer}");
    assert!(!answer.contains("hello"), "{answer}");
}

/// The `app_binding` token says who may begin a call. Its end, and a release of the calling app, end
/// no call that is open; a binding that is revoked does. A new call needs a good token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_of_an_app_outlives_its_token_but_not_its_binding() {
    use base64::Engine as _;
    use ruum_core::apps::runtime_tokens::{BINDING_TOKEN_SECONDS, BindingTokenClaims, Workload};
    use ruum_core::apps::store::RevokeReason;

    let (w, shop, _, host, _) = soon().await;
    let caller = w
        .seed_app(&shop.tenant, "caller", Access::Platform)
        .await
        .unwrap();
    let release = async || {
        let url = streaming_app("caller").await;
        let d = w
            .seed_node_deployment(&caller, Env::Live, &url)
            .await
            .unwrap();
        w.set_live(&caller, &d).await.unwrap();
    };
    release().await;
    let whole = w
        .app_binding_token(&caller, &shop, "orders", &["orders.read"])
        .await
        .unwrap();
    let part = whole.0.split('.').nth(1).unwrap();
    let claims: serde_json::Value = serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(part)
            .unwrap(),
    )
    .unwrap();
    let id = |k: &str| claims[k].as_str().unwrap().parse::<Uuid>().unwrap();
    let tenant = TenantId(id("tid"));
    // The same token with 2 s left.
    let mut short = BindingTokenClaims::new(
        ISSUER,
        &Workload {
            tenant,
            app: NodeId(id("app")),
            principal: id("sub"),
            deployment: id("dep"),
            environment: AppEnv::Live,
        },
        NodeId(shop.id.parse().unwrap()),
        id("bid"),
        "orders".into(),
        vec!["orders.read".into()],
        None,
        None,
        Vec::new(),
    );
    short.exp = ruum_core::now().unix_timestamp() + 2;
    short.iat = short.exp - BINDING_TOKEN_SECONDS;
    short.nbf = short.iat;
    let token = w.workload_tokens.sign_binding_token(&short).unwrap();
    let bearer = format!("Bearer {}", token.expose());
    let call = |path: &str| Req::get(&host, path).header("Authorization", &bearer);

    let mut stream = TcpStream::connect(w.gateway).await.unwrap();
    stream
        .write_all(
            format!("GET /stream HTTP/1.1\r\nHost: {host}\r\nAuthorization: {bearer}\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    // The app works for longer than the token lives.
    let r = send(&w, call("/later")).await;
    assert!(ruum_core::now().unix_timestamp() >= short.exp);
    assert_eq!((r.status, r.text().as_str()), (200, "late news"));
    assert_eq!(send(&w, call("/")).await.status, 401, "a new call");
    // Over the 3 s that a recheck may be kept.
    assert_stream_keeps_going(&mut stream, Duration::from_secs(4), "an ended token").await;
    release().await;
    assert_stream_keeps_going(&mut stream, Duration::from_secs(5), "a release").await;
    assert_eq!(send(&w, call("/")).await.status, 401, "a new call");

    w.state
        .services
        .apps
        .store()
        .revoke_bindings(
            &w.owner_ctx(tenant).unwrap(),
            &*w.state.services.authz,
            &[id("bid")],
            RevokeReason::Dropped,
        )
        .await
        .unwrap();
    let bound = Duration::from_secs(5) + gateway::POLL_ALLOWANCE;
    let ended = stream_closed_within(&mut stream, Instant::now(), bound).await;
    let (_, tail) = ended.expect("the stream outlived its binding");
    assert!(!tail.ends_with(b"0\r\n\r\n"));
}

/// What the gateway meets on its way to the core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Road {
    Open,
    /// Every connection ends and no new one works: the core restarts.
    Closed,
    /// Connections work, and nothing comes back.
    Silent,
}

/// A relay to the core at `to` whose road the test changes.
async fn relay(to: SocketAddr) -> (SocketAddr, tokio::sync::watch::Sender<Road>) {
    let (set, road) = tokio::sync::watch::channel(Road::Open);
    let listener = listen().await;
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut from, _)) = listener.accept().await {
            let mut road = road.clone();
            tokio::spawn(async move {
                let now = *road.borrow_and_update();
                match now {
                    Road::Closed => {}
                    Road::Silent => {
                        let _ = road.wait_for(|r| *r == Road::Closed).await;
                    }
                    Road::Open => {
                        let mut core = TcpStream::connect(to).await.unwrap();
                        tokio::select! {
                            _ = tokio::io::copy_bidirectional(&mut from, &mut core) => return,
                            _ = road.changed() => {}
                        }
                        // A silent core keeps its connections.
                        if *road.borrow() == Road::Silent {
                            let _ = road.wait_for(|r| *r == Road::Closed).await;
                        }
                    }
                }
            });
        }
    });
    (addr, set)
}

/// A rollout of the core under open answers and WebSockets (run 76, point 1): a short silence cuts
/// none, new requests get `503` meanwhile, a right that ended is cut when the core is back, and a
/// core that stays away ends all of them within the agreed time, not all at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rollout_of_the_core_cuts_nothing_and_a_long_silence_everything() {
    const EACH: usize = 12;
    let w = World::new().await.unwrap();
    let echo = WsEcho::start().await;
    let stream_url = streaming_app("live").await;
    let t = w.seed_tenant("acme").await.unwrap();
    let member = Relation::Role("member".into());
    let (kept, lost) = (
        w.seed_user(&t, "kept").await.unwrap(),
        w.seed_user(&t, "lost").await.unwrap(),
    );
    let (to_core, road) = relay(w.internal).await;
    let gw = Arc::new(Gateway::new(
        Config {
            apps_domain: APPS_DOMAIN.into(),
            platform_url: ISSUER.into(),
            ui_origin: ISSUER.into(),
        },
        w.hosts.clone(),
        Arc::new(HttpCore::new(&format!("http://{to_core}")).unwrap()),
        UserTokenSigner::generate(ISSUER),
        Arc::new(NoSiteFiles),
    ));
    let listener = listen().await;
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(ruum_gateway::serve(listener, gw.clone()));
    let mut cookies = Vec::new();
    let mut apps = Vec::new();
    for (slug, url) in [("stream", &stream_url), ("socket", &echo.url)] {
        let a = w.seed_app(&t, slug, Access::Platform).await.unwrap();
        let d = w.seed_node_deployment(&a, Env::Live, url).await.unwrap();
        w.set_live(&a, &d).await.unwrap();
        gw.upstreams.set(d.id.parse().unwrap(), url);
        let host = format!("{slug}.acme.{APPS_DOMAIN}");
        for user in [&kept, &lost] {
            w.grant(user, &a, &member).await.unwrap();
            cookies.push(session(&w, user, &host).await);
        }
        apps.push((a, host));
    }
    let (stream_host, socket_host) = (&apps[0].1, &apps[1].1);
    let mut kept_streams = Vec::new();
    let mut kept_sockets = Vec::new();
    for _ in 0..EACH {
        let (s, _) = open_stream(addr, stream_host, "/stream", Some(&cookies[0]), "live-0").await;
        kept_streams.push(s);
        let req = upgrade(socket_host, "/ws").header("Cookie", &cookies[2]);
        kept_sockets.push(open_ws(addr, req).await);
    }
    let (mut lost_stream, _) =
        open_stream(addr, stream_host, "/stream", Some(&cookies[1]), "live-0").await;
    let mut lost_socket = open_ws(
        addr,
        upgrade(socket_host, "/ws").header("Cookie", &cookies[3]),
    )
    .await;
    let all_go_on = async |streams: &mut Vec<TcpStream>, sockets: &mut Vec<WsClient>| {
        for s in streams {
            assert_stream_keeps_going(s, Duration::from_millis(250), "over a rollout").await;
        }
        for s in sockets {
            assert!(echoes(s, "still here").await, "a WebSocket closed");
        }
    };
    all_go_on(&mut kept_streams, &mut kept_sockets).await;

    // The core is away for 5 s.
    road.send_replace(Road::Closed);
    tokio::time::sleep(Duration::from_millis(4_500)).await;
    let req = Req::get(stream_host, "/").header("Cookie", &cookies[0]);
    let r = gateway::http::send(addr, &req, T).await.unwrap();
    assert_eq!(r.status, 503);
    // The right ends in this time; nobody can tell the gateway.
    for (a, _) in &apps {
        w.revoke(&lost, a, &member).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    road.send_replace(Road::Open);
    let back = Instant::now();
    let (stream, socket) = tokio::join!(
        stream_closed_within(&mut lost_stream, back, Duration::from_secs(5)),
        recv_close(&mut lost_socket, back, Duration::from_secs(5)),
    );
    assert!(stream.is_some(), "an answer outlived its right");
    assert_eq!(socket.unwrap().0.close_code(), Some(1008));
    all_go_on(&mut kept_streams, &mut kept_sockets).await;

    // The core takes questions and answers none.
    road.send_replace(Road::Silent);
    let from = Instant::now();
    let bound = Duration::from_secs(15);
    let (streams, sockets) = tokio::join!(
        futures::future::join_all(
            kept_streams
                .iter_mut()
                .map(|s| stream_closed_within(s, from, bound))
        ),
        futures::future::join_all(kept_sockets.iter_mut().map(|s| recv_close(s, from, bound))),
    );
    let mut ends: Vec<Duration> = streams.into_iter().map(|s| s.unwrap().0).collect();
    for s in sockets {
        let (frame, took) = s.unwrap();
        assert_eq!(frame.close_code(), Some(1008));
        ends.push(took);
    }
    ends.sort();
    println!("a silent core: ends {ends:?}");
    assert!(ends[0] >= Duration::from_secs(6), "{:?}", ends[0]);
    // 3 s of the cache, 10 s of the last yes.
    assert!(
        ends[2 * EACH - 1] <= Duration::from_millis(13_500),
        "{ends:?}"
    );
    assert!(
        ends[2 * EACH - 1] - ends[0] >= Duration::from_secs(1),
        "{ends:?}"
    );
    until("open requests", 0, || gw.sandboxes.open_requests()).await;
    server.abort();
}

/// Uses the invalidation feed (card GW-FEED) together with the recheck: once a stream is already
/// past `answer_recheck_after`, a feed change drops the cached session so the stream ends within
/// ~1.5 s instead of waiting for the 3 s cache TTL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalidation_feed_ends_an_open_stream_promptly() {
    let w = World::with(Opts {
        proxy: ProxyConfig {
            answer_recheck_after: Duration::from_millis(500),
            ws_recheck: Duration::from_millis(250),
            ..ProxyConfig::default()
        },
        ..Opts::default()
    })
    .await
    .unwrap();
    let app_url = streaming_app("feed").await;
    let t = w.seed_tenant("acme").await.unwrap();
    let a = w.seed_app(&t, "garden", Access::Platform).await.unwrap();
    let d = w
        .seed_node_deployment(&a, Env::Live, &app_url)
        .await
        .unwrap();
    w.set_live(&a, &d).await.unwrap();
    let user = w.seed_user(&t, "mari").await.unwrap();
    let member = Relation::Role("member".into());
    w.grant(&user, &a, &member).await.unwrap();
    let host = format!("garden.acme.{APPS_DOMAIN}");
    let cookie = session(&w, &user, &host).await;

    let (mut stream, _) = open_stream(w.gateway, &host, "/quiet", Some(&cookie), "open").await;
    // Let the first recheck run so the session is freshly cached for the full CHECK_TTL (3 s).
    tokio::time::sleep(Duration::from_millis(800)).await;
    w.revoke(&user, &a, &member).await.unwrap();
    let q = w.query(&d).unwrap();
    let item = NewInvalidation::app_roles_changed(q.tenant_id, q.app_id).item(None);
    w.gw.drop_changed(Changes::of(&[item]));

    let since = Instant::now();
    let (took, _) = stream_closed_within(&mut stream, since, Duration::from_secs(2))
        .await
        .expect("the stream did not end promptly after feed invalidation");
    assert!(
        took < CHECK_TTL,
        "waited for TTL instead of using feed invalidation: {took:?}"
    );
}

/// A counted `CoreApi` for short-answer and load-measurement tests.
struct CountingCore {
    deployments: AtomicUsize,
    sessions: AtomicUsize,
    public: bool,
}

#[async_trait]
impl CoreApi for CountingCore {
    async fn deployment(&self, _: &DeploymentQuery) -> CoreResult<Option<DeploymentInfo>> {
        self.deployments.fetch_add(1, Ordering::SeqCst);
        Ok(Some(DeploymentInfo {
            environment: AppEnv::Live,
            access: if self.public { "public" } else { "platform" }.into(),
            public_approved: self.public,
            public_role: None,
            serving: true,
            sandbox: false,
            telemetry_mode: "privacy".into(),
            report_widget_enabled: false,
            report_widget_position: "bottom_right".into(),
        }))
    }
    async fn redeem(&self, _: &RedeemRequest) -> CoreResult<Option<RedeemResponse>> {
        Ok(None)
    }
    async fn session(&self, r: &SessionRequest) -> CoreResult<Option<SessionInfo>> {
        self.sessions.fetch_add(1, Ordering::SeqCst);
        Ok(Some(SessionInfo {
            sub: format!("pairwise:{}", r.session),
            allowed: true,
            roles: vec!["member".into()],
            admitted: true,
            session_id: None,
        }))
    }
    async fn end_session(&self, _: &EndSessionRequest) -> CoreResult<()> {
        Ok(())
    }
    async fn agent(&self, _: &AgentRequest) -> CoreResult<AgentAnswer> {
        Ok(AgentAnswer::Foreign)
    }
    async fn partner_key(&self, _: &PartnerKeyQuery) -> CoreResult<Option<PartnerKeyInfo>> {
        Ok(None)
    }
}

/// Card LR-3 ("Done when" 2): a short answer costs no recheck (no extra question to the core),
/// while a long answer on the same gateway does trigger rechecks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_short_answer_costs_no_recheck() {
    let hosts = Arc::new(MemoryHostLookup::default());
    let core = Arc::new(CountingCore {
        deployments: AtomicUsize::new(0),
        sessions: AtomicUsize::new(0),
        public: false,
    });
    let gw = Arc::new(
        Gateway::new(
            Config {
                apps_domain: APPS_DOMAIN.into(),
                platform_url: ISSUER.into(),
                ui_origin: ISSUER.into(),
            },
            hosts.clone(),
            core.clone(),
            UserTokenSigner::generate(ISSUER),
            Arc::new(NoSiteFiles),
        )
        .with_proxy(ProxyConfig {
            answer_recheck_after: Duration::from_millis(300),
            ws_recheck: Duration::from_millis(100),
            ..ProxyConfig::default()
        }),
    );
    let host_name = format!("garden.acme.{APPS_DOMAIN}");
    let dep = Uuid::now_v7();
    hosts.set(
        parse(&host_name, APPS_DOMAIN).unwrap(),
        Resolved {
            tenant_id: TenantId::new(),
            app_id: NodeId::new(),
            deployment_id: dep,
        },
    );
    let upstream = streaming_app("short").await;
    gw.upstreams.set(dep, &upstream);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = listener.local_addr().unwrap();
    let server = tokio::spawn(ruum_gateway::serve(listener, gw.clone()));

    // Ten short answers: only the first request asks the core; zero rechecks.
    for _ in 0..10 {
        let r = gateway::http::send(
            gw_addr,
            &Req::get(&host_name, "/").header("Cookie", "__Host-ruum_app=s1"),
            T,
        )
        .await
        .unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.text(), "short");
    }
    assert_eq!(core.deployments.load(Ordering::SeqCst), 1);
    assert_eq!(core.sessions.load(Ordering::SeqCst), 1);

    // Even with cold caches, one short answer asks the core exactly once (zero rechecks).
    gw.drop_all();
    let r = gateway::http::send(
        gw_addr,
        &Req::get(&host_name, "/").header("Cookie", "__Host-ruum_app=s1"),
        T,
    )
    .await
    .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(core.deployments.load(Ordering::SeqCst), 2);
    assert_eq!(core.sessions.load(Ordering::SeqCst), 2);

    // Positive control: a streaming answer open past `answer_recheck_after` DOES recheck.
    gw.drop_all();
    let (_stream, _) = open_stream(
        gw_addr,
        &host_name,
        "/quiet",
        Some("__Host-ruum_app=s1"),
        "open",
    )
    .await;
    assert_eq!(core.sessions.load(Ordering::SeqCst), 3);
    gw.drop_all();
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        core.sessions.load(Ordering::SeqCst) > 3,
        "expected recheck to ask the core for a long answer"
    );
    server.abort();
}

/// Card LR-3 ("Done when" 3): a download goes on over a publish until the old instance stops,
/// while the visitor's right is still checked against the new deployment.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_download_goes_on_over_a_publish_until_the_old_instance_stops() {
    let w = World::new().await.unwrap();
    let v1_url = streaming_app("v1").await;
    let v2_url = streaming_app("v2").await;
    let t = w.seed_tenant("acme").await.unwrap();
    let a = w.seed_app(&t, "garden", Access::Platform).await.unwrap();
    let v1 = w
        .seed_node_deployment(&a, Env::Live, &v1_url)
        .await
        .unwrap();
    w.set_live(&a, &v1).await.unwrap();

    let kept = w.seed_user(&t, "kept").await.unwrap();
    let lost = w.seed_user(&t, "lost").await.unwrap();
    let member = Relation::Role("member".into());
    w.grant(&kept, &a, &member).await.unwrap();
    w.grant(&lost, &a, &member).await.unwrap();
    let host = format!("garden.acme.{APPS_DOMAIN}");
    let kept_cookie = session(&w, &kept, &host).await;
    let lost_cookie = session(&w, &lost, &host).await;

    // Both start downloads from v1.
    let (mut kept_dl, _) =
        open_stream(w.gateway, &host, "/stream", Some(&kept_cookie), "v1-0").await;
    let (mut lost_dl, _) =
        open_stream(w.gateway, &host, "/stream", Some(&lost_cookie), "v1-0").await;

    // Publish v2; new requests go to v2.
    let v2 = w
        .seed_node_deployment(&a, Env::Live, &v2_url)
        .await
        .unwrap();
    w.set_live(&a, &v2).await.unwrap();
    let fresh = send(&w, Req::get(&host, "/").header("Cookie", &kept_cookie)).await;
    assert_eq!(fresh.status, 200);
    assert_eq!(fresh.text(), "v2");

    // Both downloads keep streaming past `answer_recheck_after` (4 s) and multiple rechecks.
    tokio::join!(
        assert_stream_keeps_going(
            &mut kept_dl,
            Duration::from_secs(6),
            "kept download over publish",
        ),
        assert_stream_keeps_going(
            &mut lost_dl,
            Duration::from_secs(6),
            "lost download over publish",
        ),
    );

    // Revoking a role AFTER the publish still ends that person's draining download within 5 s.
    w.revoke(&lost, &a, &member).await.unwrap();
    let since = Instant::now();
    let bound = Duration::from_secs(5) + gateway::POLL_ALLOWANCE;
    let (took, _) = stream_closed_within(&mut lost_dl, since, bound)
        .await
        .expect("the draining download did not end after role removal");
    assert!(took <= bound, "{took:?}");

    // The kept person's download is still alive until the old instance stops.
    assert_stream_keeps_going(
        &mut kept_dl,
        Duration::from_secs(1),
        "kept download before stop",
    )
    .await;
    w.stop_instance(&v1).await.unwrap();
    let (closed, _) = stream_closed_within(&mut kept_dl, Instant::now(), Duration::from_secs(5))
        .await
        .expect("the download did not end after the old instance stopped");
    assert!(closed < Duration::from_secs(5));
}

/// A minimal raw WebSocket server whose path selects how it closes:
/// - `/close-1000`: sends close frame `1000` and closes TCP.
/// - `/close-4000-split`: sends close frame `4000` split across two writes and closes TCP.
/// - `/close-empty`: sends an empty close frame (`0x88, 0x00`) and closes TCP.
/// - `/close-linger`: sends close frame `1000` and keeps TCP open until `release` notifies.
/// - `/late-hello`: answers `101` after 1 s, and a text frame `hello` right behind it.
/// - `/partial-frame`: sends an incomplete text frame (`0x81, 0x0a, "ab"`) and closes TCP.
async fn raw_close_server(release: Arc<tokio::sync::Notify>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let release = release.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if s.read(&mut byte).await.unwrap_or(0) == 0 {
                        return;
                    }
                    head.push(byte[0]);
                }
                let text = String::from_utf8_lossy(&head).into_owned();
                let path = text
                    .lines()
                    .next()
                    .and_then(|l| l.split(' ').nth(1))
                    .unwrap_or("/")
                    .to_string();
                let key = text
                    .lines()
                    .filter_map(|l| l.split_once(':'))
                    .find(|(n, _)| n.trim().eq_ignore_ascii_case("sec-websocket-key"))
                    .map(|(_, v)| v.trim().to_string())
                    .unwrap_or_default();
                let accept = websocket_accept(&key);
                if path == "/late-hello" {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                let resp = format!(
                    "HTTP/1.1 101 Switching Protocols\r\n\
                     Upgrade: websocket\r\n\
                     Connection: Upgrade\r\n\
                     Sec-WebSocket-Accept: {accept}\r\n\r\n"
                );
                if s.write_all(resp.as_bytes()).await.is_err() {
                    return;
                }
                match path.as_str() {
                    "/close-1000" => {
                        let _ = s.write_all(&[0x88, 0x02, 0x03, 0xE8]).await;
                        let _ = s.flush().await;
                    }
                    "/close-4000-split" => {
                        let _ = s.write_all(&[0x88, 0x02]).await;
                        let _ = s.flush().await;
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        let _ = s.write_all(&[0x0F, 0xA0]).await;
                        let _ = s.flush().await;
                    }
                    "/close-empty" => {
                        let _ = s.write_all(&[0x88, 0x00]).await;
                        let _ = s.flush().await;
                    }
                    "/close-linger" => {
                        let _ = s.write_all(&[0x88, 0x02, 0x03, 0xE8]).await;
                        let _ = s.flush().await;
                        release.notified().await;
                    }
                    "/late-hello" => {
                        let _ = s.write_all(b"\x81\x05hello").await;
                        release.notified().await;
                    }
                    "/partial-frame" => {
                        let _ = s.write_all(&[0x81, 0x0A, b'a', b'b']).await;
                        let _ = s.flush().await;
                    }
                    _ => {}
                }
                let _ = s.shutdown().await;
            });
        }
    });
    format!("http://{addr}")
}

/// Card LR-3 ("Done when" 4): after a publish sockets get `1012` within 5 s, after a lost right
/// `1008`, after a sleep (app side ending between frames without its own close frame) `1001`, and
/// when the app ends mid-frame a bare cut without `1001`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn websockets_close_with_1012_on_publish_1008_on_lost_right_and_1001_on_sleep() {
    let w = World::new().await.unwrap();
    let ws1 = WsEcho::start().await;
    let ws2 = WsEcho::start().await;
    let ws_other = WsEcho::start().await;

    let t = w.seed_tenant("acme").await.unwrap();
    let a = w.seed_app(&t, "garden", Access::Platform).await.unwrap();
    let v1: Deployment = w
        .seed_node_deployment(&a, Env::Live, &ws1.url)
        .await
        .unwrap();
    w.set_live(&a, &v1).await.unwrap();

    let other = w.seed_app(&t, "orchard", Access::Platform).await.unwrap();
    let d_other = w
        .seed_node_deployment(&other, Env::Live, &ws_other.url)
        .await
        .unwrap();
    w.set_live(&other, &d_other).await.unwrap();

    let u1 = w.seed_user(&t, "u1").await.unwrap();
    let u2 = w.seed_user(&t, "u2").await.unwrap();
    let member = Relation::Role("member".into());
    w.grant(&u1, &a, &member).await.unwrap();
    w.grant(&u2, &other, &member).await.unwrap();

    let host = format!("garden.acme.{APPS_DOMAIN}");
    let other_host = format!("orchard.acme.{APPS_DOMAIN}");
    let c1 = session(&w, &u1, &host).await;
    let c2 = session(&w, &u2, &other_host).await;

    // Open 6 sockets on `garden` and 1 control socket on `orchard`.
    let mut sockets = Vec::new();
    for i in 0..6 {
        let mut s = open_ws(w.gateway, upgrade(&host, "/ws").header("Cookie", &c1)).await;
        assert!(echoes(&mut s, &format!("s{i}")).await);
        sockets.push(s);
    }
    let mut control = open_ws(w.gateway, upgrade(&other_host, "/ws").header("Cookie", &c2)).await;
    assert!(echoes(&mut control, "ctrl").await);

    // 1. Publish v2: every socket on `garden` closes with 1012 within 5 s; `orchard` stays open.
    let v2 = w
        .seed_node_deployment(&a, Env::Live, &ws2.url)
        .await
        .unwrap();
    w.set_live(&a, &v2).await.unwrap();
    let since = Instant::now();
    let bound = Duration::from_secs(5) + gateway::POLL_ALLOWANCE;
    let results = futures::future::join_all(sockets.iter_mut().map(|s| async {
        let (frame, took) = recv_close(s, since, bound)
            .await
            .expect("socket did not receive 1012 after publish");
        let after = s.recv(Duration::from_secs(2)).await.unwrap();
        (frame, took, after)
    }))
    .await;
    for (frame, took, after) in results {
        assert_eq!(frame.close_code(), Some(1012), "expected 1012: {frame:?}");
        assert!(took <= bound, "1012 took {took:?}");
        assert_eq!(after, None, "no second frame after 1012");
    }
    assert!(echoes(&mut control, "ctrl-2").await);

    // 2. Lost right: socket on v2 closes with 1008 within 5 s.
    let mut lost_ws = open_ws(w.gateway, upgrade(&host, "/ws").header("Cookie", &c1)).await;
    assert!(echoes(&mut lost_ws, "v2").await);
    w.revoke(&u1, &a, &member).await.unwrap();
    let since = Instant::now();
    let (frame, took) = recv_close(&mut lost_ws, since, bound)
        .await
        .expect("socket did not receive 1008 after lost right");
    assert_eq!(frame.close_code(), Some(1008));
    assert!(took <= bound, "1008 took {took:?}");
    assert_eq!(lost_ws.recv(Duration::from_secs(2)).await.unwrap(), None);

    // 3. Sleep / instance stop without an app close frame: visitor gets 1001.
    w.stop_instance(&d_other).await.unwrap();
    let (frame, _) = recv_close(&mut control, Instant::now(), Duration::from_secs(5))
        .await
        .expect("socket did not receive 1001 after instance stopped");
    assert_eq!(frame.close_code(), Some(1001));
    assert_eq!(control.recv(Duration::from_secs(2)).await.unwrap(), None);

    // 4. App ends inside a frame: bare cut, no 1001 appended.
    let release = Arc::new(tokio::sync::Notify::new());
    let raw_url = raw_close_server(release).await;
    let t_raw = w.seed_tenant("beta").await.unwrap();
    w.set_public_approval(&t_raw, true).await.unwrap();
    let raw_app = w.seed_app(&t_raw, "partial", Access::Public).await.unwrap();
    let d_raw = w
        .seed_node_deployment(&raw_app, Env::Live, &raw_url)
        .await
        .unwrap();
    w.set_live(&raw_app, &d_raw).await.unwrap();
    let raw_host = format!("partial.beta.{APPS_DOMAIN}");
    let mut s = TcpStream::connect(w.gateway).await.unwrap();
    s.write_all(
        format!(
            "GET /partial-frame HTTP/1.1\r\nHost: {raw_host}\r\n\
             Origin: https://{raw_host}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
             Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let mut raw_bytes = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut raw_bytes))
        .await
        .expect("bare cut timeout")
        .unwrap();
    let body_at = raw_bytes
        .windows(4)
        .position(|win| win == b"\r\n\r\n")
        .expect("101 head")
        + 4;
    assert_eq!(&raw_bytes[body_at..], &[0x81, 0x0A, b'a', b'b']);
}

/// Card LR-3 ("Done when" 5): an app's own close frame (normal, split across writes, empty, or
/// followed by a publish while lingering) is forwarded as-is and never followed by a second one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_apps_own_close_frame_is_not_followed_by_a_second_one() {
    let w = World::with(Opts {
        proxy: ProxyConfig {
            ws_recheck: Duration::from_millis(200),
            ws_restart_spread: Duration::ZERO,
            ..ProxyConfig::default()
        },
        ..Opts::default()
    })
    .await
    .unwrap();
    let release = Arc::new(tokio::sync::Notify::new());
    let server_url = raw_close_server(release.clone()).await;
    let t = w.seed_tenant("acme").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, "closer", Access::Public).await.unwrap();
    let d1 = w
        .seed_node_deployment(&a, Env::Live, &server_url)
        .await
        .unwrap();
    w.set_live(&a, &d1).await.unwrap();
    let host = format!("closer.acme.{APPS_DOMAIN}");

    for (path, want_code) in [
        ("/close-1000", Some(1000u16)),
        ("/close-4000-split", Some(4000u16)),
        ("/close-empty", None),
    ] {
        let mut c = open_ws(w.gateway, upgrade(&host, path)).await;
        let f = c
            .recv(Duration::from_secs(5))
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("{path}: expected app close frame"));
        assert_eq!(f.opcode, 8, "{path}");
        assert_eq!(f.close_code(), want_code, "{path}");
        assert_eq!(
            c.recv(Duration::from_secs(2)).await.unwrap(),
            None,
            "{path}: gateway sent a second close frame"
        );
    }

    // Even when a publish happens after the app already sent its close frame (while the TCP
    // connection is still open), the gateway must not send a second close frame (1012).
    let mut c = open_ws(w.gateway, upgrade(&host, "/close-linger")).await;
    let f = c
        .recv(Duration::from_secs(5))
        .await
        .unwrap()
        .expect("app close frame");
    assert_eq!((f.opcode, f.close_code()), (8, Some(1000)));
    let d2 = w
        .seed_node_deployment(&a, Env::Live, &server_url)
        .await
        .unwrap();
    w.set_live(&a, &d2).await.unwrap();
    assert_eq!(
        c.recv(Duration::from_secs(5)).await.unwrap(),
        None,
        "gateway appended a second close frame on publish"
    );
    release.notify_waiters();
}

fn percentiles(what: &str, mut times: Vec<Duration>) {
    times.sort();
    let at = |p: usize| times[(times.len() * p / 100).min(times.len() - 1)];
    println!(
        "{what}: n={} p50={:?} p99={:?} max={:?}",
        times.len(),
        at(50),
        at(99),
        at(100)
    );
}

/// Card LR-3 ("Done when" 6): measures the recheck load at the open request cap
/// (`HoldConfig::default().open_global` = 1024) for both 1024 distinct signed-in sessions (worst
/// case for cache cardinality) and 1024 anonymous visitors on public apps (shared cache), plus
/// probe latency while all streams are rechecking.
///
/// Run on the build server:
/// ```sh
/// ulimit -n 65536 # each open answer needs 4 of them here
/// cargo test -p ruum-gateway --release --test long_answers_and_close_codes \
///   measure_recheck_load_at_open_request_cap -- --ignored --nocapture
/// ```
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement (open request cap load, ~35 s)"]
async fn measure_recheck_load_at_open_request_cap() {
    const TENANTS: usize = 4;
    const APPS_PER_TENANT: usize = 4;
    const USERS_PER_APP: usize = 64;
    // 1024 == HoldConfig::default().open_global
    const CAP: usize = TENANTS * APPS_PER_TENANT * USERS_PER_APP;
    assert_eq!(CAP, HoldConfig::default().open_global);

    let upstream = streaming_app("load").await;

    for (mode, public) in [
        ("signed-in (1024 distinct sessions)", false),
        ("public (16 apps, shared cache)", true),
    ] {
        let hosts = Arc::new(MemoryHostLookup::default());
        let core = Arc::new(CountingCore {
            deployments: AtomicUsize::new(0),
            sessions: AtomicUsize::new(0),
            public,
        });
        let gw = Arc::new(Gateway::new(
            Config {
                apps_domain: APPS_DOMAIN.into(),
                platform_url: ISSUER.into(),
                ui_origin: ISSUER.into(),
            },
            hosts.clone(),
            core.clone(),
            UserTokenSigner::generate(ISSUER),
            Arc::new(NoSiteFiles),
        ));

        let mut app_hosts = Vec::with_capacity(TENANTS * APPS_PER_TENANT);
        for ti in 0..TENANTS {
            let tid = TenantId::new();
            for ai in 0..APPS_PER_TENANT {
                let host_name = format!("app{ai}.tenant{ti}.{APPS_DOMAIN}");
                let dep = Uuid::now_v7();
                hosts.set(
                    parse(&host_name, APPS_DOMAIN).unwrap(),
                    Resolved {
                        tenant_id: tid,
                        app_id: NodeId::new(),
                        deployment_id: dep,
                    },
                );
                gw.upstreams.set(dep, &upstream);
                app_hosts.push(host_name);
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gw_addr = listener.local_addr().unwrap();
        let server = tokio::spawn(ruum_gateway::serve(listener, gw.clone()));

        // Open CAP streaming answers in batches.
        let mut streams = Vec::with_capacity(CAP);
        for (app_idx, host_name) in app_hosts.iter().enumerate() {
            let opened = futures::future::join_all((0..USERS_PER_APP).map(|u| {
                let cookie = (!public).then(|| format!("__Host-ruum_app=s-{app_idx}-{u}"));
                let host_name = host_name.clone();
                async move {
                    let (s, _) =
                        open_stream(gw_addr, &host_name, "/quiet", cookie.as_deref(), "open").await;
                    s
                }
            }))
            .await;
            streams.extend(opened);
        }
        assert_eq!(gw.sandboxes.open_requests(), CAP);

        // Wait until all CAP streams have entered the recheck loop.
        tokio::time::sleep(ProxyConfig::default().answer_recheck_after + Duration::from_secs(1))
            .await;

        let window = Duration::from_secs(10);
        let h0 = hosts.lookups();
        let d0 = core.deployments.load(Ordering::SeqCst);
        let s0 = core.sessions.load(Ordering::SeqCst);
        let started = Instant::now();
        // The most questions in any 100 ms: rechecks are spread, not all at once.
        let asked = || {
            hosts.lookups()
                + core.deployments.load(Ordering::SeqCst)
                + core.sessions.load(Ordering::SeqCst)
        };
        let (mut last, mut peak) = (asked(), 0);
        while started.elapsed() < window {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let now = asked();
            peak = peak.max(now - last);
            last = now;
        }
        let elapsed = started.elapsed().as_secs_f64();
        let dh = hosts.lookups() - h0;
        let dd = core.deployments.load(Ordering::SeqCst) - d0;
        let ds = core.sessions.load(Ordering::SeqCst) - s0;
        assert_eq!(gw.sandboxes.open_requests(), CAP);
        println!(
            "{mode}: open={CAP} window={elapsed:.2}s host_lookups={dh} ({:.1}/s) \
             deployments={dd} ({:.1}/s) sessions={ds} ({:.1}/s) \
             peak={peak} in 100 ms",
            dh as f64 / elapsed,
            dd as f64 / elapsed,
            ds as f64 / elapsed,
        );

        // Free one slot and measure short-request probe latency while 1023 streams recheck.
        streams.pop();
        until("open requests", CAP - 1, || gw.sandboxes.open_requests()).await;
        // In the workspace with the free place: the others have their share.
        let probe_host = app_hosts.last().unwrap();
        let mut latencies = Vec::with_capacity(50);
        for _ in 0..50 {
            let mut req = Req::get(probe_host, "/");
            if !public {
                req = req.header("Cookie", "__Host-ruum_app=probe-user");
            }
            let t0 = Instant::now();
            let r = gateway::http::send(gw_addr, &req, T).await.unwrap();
            assert_eq!(r.status, 200);
            latencies.push(t0.elapsed());
        }
        percentiles(&format!("{mode} probe"), latencies);

        drop(streams);
        until("open requests", 0, || gw.sandboxes.open_requests()).await;
        server.abort();
    }
}

/// The gateway stops: no new connection, a running answer ends whole, a WebSocket closes with
/// `1012`, a stream that never ends is cut at the limit, and the counts reach the core.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gateway_that_stops_lets_answers_end_and_writes_its_counts() {
    let w = World::new().await.unwrap();
    let echo = WsEcho::start().await;
    let slow = axum::Router::new().route(
        "/slow",
        axum::routing::get(|| async {
            tokio::time::sleep(Duration::from_millis(800)).await;
            "the whole answer"
        }),
    );
    let slow = slow.fallback_service(axum::routing::any(|| async {
        let ticks = futures::stream::unfold((), |()| async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Some((Ok::<_, std::io::Error>(bytes::Bytes::from("tick\n")), ()))
        });
        Response::new(Body::from_stream(ticks))
    }));
    let listener = listen().await;
    let slow_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, slow).await });

    // The core takes the counts from a gateway with this credential.
    let credential = SecretValue::new(format!("t6-stop-{}", Uuid::now_v7().simple()));
    w.state
        .services
        .telemetry
        .set_browser_auth(Arc::new(BrowserSourceAuthenticator::with_token(
            credential.clone(),
        )));
    let core = HttpCore::new(&format!("http://{}", w.internal))
        .unwrap()
        .with_token(Some(credential));
    let (stop, stopped) = ruum_core::process::stop_pair();
    let times = ruum_gateway::StopTimes {
        drain: Duration::from_secs(3),
        ws_spread: Duration::from_millis(500),
        last_writes: Duration::from_secs(5),
    };
    let gw = Arc::new(
        Gateway::new(
            Config {
                apps_domain: APPS_DOMAIN.into(),
                platform_url: ISSUER.into(),
                ui_origin: ISSUER.into(),
            },
            w.hosts.clone(),
            Arc::new(core),
            UserTokenSigner::generate(ISSUER),
            Arc::new(NoSiteFiles),
        )
        .with_stop(stopped, times),
    );
    let listener = listen().await;
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(ruum_gateway::serve(listener, gw.clone()));
    let t = w.seed_tenant("acme").await.unwrap();
    let user = w.seed_user(&t, "mari").await.unwrap();
    let mut apps = Vec::new();
    for (slug, url) in [("slow", &slow_url), ("socket", &echo.url)] {
        let a = w.seed_app(&t, slug, Access::Platform).await.unwrap();
        let d = w.seed_node_deployment(&a, Env::Live, url).await.unwrap();
        w.set_live(&a, &d).await.unwrap();
        gw.upstreams.set(d.id.parse().unwrap(), url);
        let member = Relation::Role("member".into());
        w.grant(&user, &a, &member).await.unwrap();
        let host = format!("{slug}.acme.{APPS_DOMAIN}");
        let cookie = session(&w, &user, &host).await;
        apps.push((a, d, host, cookie));
    }
    let (slow_host, socket_host) = (apps[0].2.clone(), apps[1].2.clone());
    let (mut endless, _) =
        open_stream(addr, &slow_host, "/endless", Some(&apps[0].3), "tick").await;
    let mut socket = open_ws(
        addr,
        upgrade(&socket_host, "/ws").header("Cookie", &apps[1].3),
    )
    .await;
    assert!(echoes(&mut socket, "open").await);
    let ask = Req::get(&slow_host, "/slow").header("Cookie", &apps[0].3);
    let answer = tokio::spawn(async move { gateway::http::send(addr, &ask, T).await });
    tokio::time::sleep(Duration::from_millis(300)).await;

    stop.stop();
    let from = Instant::now();
    let limit = Duration::from_secs(10);
    let (closed, cut) = tokio::join!(
        recv_close(&mut socket, from, limit),
        stream_closed_within(&mut endless, from, limit),
    );
    assert!(TcpStream::connect(addr).await.is_err());
    let (frame, took) = closed.expect("the WebSocket closes");
    assert_eq!(frame.close_code(), Some(1012));
    assert!(took < times.drain, "{took:?}");
    let answer = answer.await.unwrap().unwrap();
    assert_eq!(
        (answer.status, answer.text()),
        (200, "the whole answer".into())
    );
    server.await.unwrap().unwrap();
    let (took, _) = cut.expect("the endless answer is cut");
    assert!(took >= times.drain, "it got its time: {took:?}");
    assert!(from.elapsed() < limit);

    // What is written is not written again.
    assert_eq!(gw.flush_metrics().await.unwrap(), 0);
    let now = ruum_core::now();
    let hour = time::Duration::hours(1);
    let totals = w.state.services.apps.store().gateway_metric_totals(
        TenantId(t.id.parse().unwrap()),
        NodeId(apps[0].0.id.parse().unwrap()),
        apps[0].1.id.parse().unwrap(),
        now - hour,
        now + hour,
    );
    assert!(totals.await.unwrap().requests >= 1);
}
