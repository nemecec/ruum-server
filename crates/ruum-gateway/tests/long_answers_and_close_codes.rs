//! Recheck of long HTTP answers and WebSocket close codes (card LR-3, finding F-2), against the
//! T-6 world of `tests/support` and a counted core.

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
use ruum_core::{NodeId, TenantId};
use ruum_gateway::core_api::{CHECK_TTL, CoreApi, CoreResult};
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
        let left = bound.saturating_duration_since(since.elapsed());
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
    let head = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\n{cookie_line}Connection: close\r\n\r\n"
    );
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
        let left = bound.saturating_duration_since(since.elapsed());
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
    assert_stream_keeps_going(&mut kept_dl, Duration::from_secs(1), "kept download before stop")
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
    let mut control = open_ws(
        w.gateway,
        upgrade(&other_host, "/ws").header("Cookie", &c2),
    )
    .await;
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
                    let (s, _) = open_stream(
                        gw_addr,
                        &host_name,
                        "/quiet",
                        cookie.as_deref(),
                        "open",
                    )
                    .await;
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
        tokio::time::sleep(window).await;
        let elapsed = started.elapsed().as_secs_f64();
        let dh = hosts.lookups() - h0;
        let dd = core.deployments.load(Ordering::SeqCst) - d0;
        let ds = core.sessions.load(Ordering::SeqCst) - s0;
        assert_eq!(gw.sandboxes.open_requests(), CAP);
        println!(
            "{mode}: open={CAP} window={elapsed:.2}s host_lookups={dh} ({:.1}/s) \
             deployments={dd} ({:.1}/s) sessions={ds} ({:.1}/s)",
            dh as f64 / elapsed,
            dd as f64 / elapsed,
            ds as f64 / elapsed,
        );

        // Free one slot and measure short-request probe latency while 1023 streams recheck.
        streams.pop();
        until("open requests", CAP - 1, || gw.sandboxes.open_requests()).await;
        let probe_host = &app_hosts[0];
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
