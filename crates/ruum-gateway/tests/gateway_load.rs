//! End-to-end tests for card GATEWAY-LOAD:
//! - G1A-3: per-source rate limits before DB/core on host-name, cookie and bearer floods
//! - T-189: per-source and per-app budgets before DB/core on unknown partner keys (answering 401)
//! - T-101: one fresh-connection retry for safe, idempotent bodyless requests after a kept
//!   connection closes before answering; requests with side effects or bodies are never sent twice
//! - P-92: a request with a body probes a cached ready address before consuming its body and
//!   wakes a sandbox stopped within `READY_TTL`

mod support;

use support::*;

use ruum_core::apps::apis::{CreateAppApiKey, generate_partner_key};
use ruum_gateway::lookup_limits::{
    CREDENTIAL_MISS_PER_SOURCE_PER_MINUTE, HOST_MISS_PER_SOURCE_PER_MINUTE, LookupLimitsConfig,
    PARTNER_KEY_MISS_PER_SOURCE_PER_MINUTE, PARTNER_KEY_UNKNOWN_PER_APP_PER_MINUTE,
};
use ruum_testkit::gateway::{self, Access, Echo, Env, GatewayWorld, Req, Resp};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const T: Duration = Duration::from_secs(20);

async fn send(w: &World, req: Req) -> Resp {
    gateway::http::send(w.gateway, &req, T)
        .await
        .expect("the gateway answers")
}

/// Backlog G1A-3: a flood of new unknown host names from one source stops before Postgres is
/// asked, while another space's visitor from another source still reaches its app immediately.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_flood_of_new_host_names_from_one_source_does_not_affect_another_space() {
    assert!(HOST_MISS_PER_SOURCE_PER_MINUTE > 0);
    let w = World::with(Opts {
        lookup_limits: Some(LookupLimitsConfig {
            host_miss_per_source: 6,
            ..LookupLimitsConfig::default()
        }),
        ..Opts::default()
    })
    .await
    .unwrap();

    // Another space with a serving public app (uncached until visited).
    let beta = w.seed_tenant("beta").await.unwrap();
    w.set_public_approval(&beta, true).await.unwrap();
    let app_b = w.seed_app(&beta, "orchard", Access::Public).await.unwrap();
    let dep_b = w
        .seed_deployment(
            &app_b,
            Env::Live,
            &gateway::files(&[("index.html", b"orchard-ok")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&app_b, &dep_b).await.unwrap();
    let host_b = format!("orchard.beta.{APPS_DOMAIN}");

    let before = w.hosts.lookups();
    let mut limited = 0usize;
    for i in 0..20 {
        let h = format!("ghost{i}.acme.{APPS_DOMAIN}");
        let r = send(&w, Req::get(&h, "/").header("X-Forwarded-For", "198.51.100.10")).await;
        if r.status == 429 {
            assert!(r.header("retry-after").is_some());
            limited += 1;
        } else {
            assert_eq!(r.status, 404, "unexpected status for unknown host {h}");
        }
    }
    assert!(limited > 0, "the host-name flood was never rate-limited");
    let after_flood = w.hosts.lookups();
    assert!(
        after_flood - before <= 6,
        "too many host lookups reached the store: {}",
        after_flood - before
    );

    // Another space's visitor from another source reaches its app (even uncached) without error.
    let victim = send(
        &w,
        Req::get(&host_b, "/").header("X-Forwarded-For", "203.0.113.20"),
    )
    .await;
    assert_eq!(victim.status, 200, "{}", victim.text());
    assert_eq!(victim.text(), "orchard-ok");
}

/// Backlog G1A-3: a flood of random cookies or random bearer JWTs from one source is limited
/// before the core is asked, while another space's visitor (signed in or anonymous) still works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_flood_of_random_cookies_or_bearers_does_not_affect_another_space() {
    assert!(CREDENTIAL_MISS_PER_SOURCE_PER_MINUTE > 0);
    let w = World::with(Opts {
        lookup_limits: Some(LookupLimitsConfig {
            credential_miss_per_source: 5,
            ..LookupLimitsConfig::default()
        }),
        ..Opts::default()
    })
    .await
    .unwrap();

    // Space A: target of the floods.
    let acme = w.seed_tenant("acme").await.unwrap();
    w.set_public_approval(&acme, true).await.unwrap();
    let app_a = w.seed_app(&acme, "garden", Access::Public).await.unwrap();
    let dep_a = w
        .seed_deployment(
            &app_a,
            Env::Live,
            &gateway::files(&[("index.html", b"garden-ok")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&app_a, &dep_a).await.unwrap();
    let host_a = format!("garden.acme.{APPS_DOMAIN}");

    // Space B: innocent space with a signed-in visitor.
    let beta = w.seed_tenant("beta").await.unwrap();
    w.set_public_approval(&beta, true).await.unwrap();
    let app_b = w.seed_app(&beta, "orchard", Access::Public).await.unwrap();
    let dep_b = w
        .seed_deployment(
            &app_b,
            Env::Live,
            &gateway::files(&[("index.html", b"orchard-ok")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&app_b, &dep_b).await.unwrap();
    let host_b = format!("orchard.beta.{APPS_DOMAIN}");
    let mari = w.seed_user(&beta, "mari").await.unwrap();
    let (target, nonce) = code_for(&w, &mari, &host_b).await;
    let cb = w
        .gateway_get(&host_b, &target, Some(&format!("__Host-ruum_auth={nonce}")))
        .await
        .unwrap();
    let mari_cookie = format!(
        "__Host-ruum_app={}",
        cookie_value(&cb, "__Host-ruum_app").expect("session cookie")
    );

    // Flood 1: random session cookies from source 198.51.100.11.
    let mut cookie_429 = 0usize;
    for i in 0..15 {
        let r = send(
            &w,
            Req::get(&host_a, "/")
                .header("X-Forwarded-For", "198.51.100.11")
                .header("Cookie", &format!("__Host-ruum_app=bogus-cookie-{i}")),
        )
        .await;
        if r.status == 429 {
            cookie_429 += 1;
        }
    }
    assert_eq!(
        cookie_429, 10,
        "after 5 uncached cookies, the next 10 must be refused with 429"
    );

    // Flood 2: random JWT bearers from source 198.51.100.12.
    let mut bearer_429 = 0usize;
    for i in 0..15 {
        let r = send(
            &w,
            Req::get(&host_a, "/")
                .header("X-Forwarded-For", "198.51.100.12")
                .header("Authorization", &format!("Bearer eyJhbGciOiJub25lIn0.eyJzdWIiOiJ4In0.sig{i}")),
        )
        .await;
        if r.status == 429 {
            bearer_429 += 1;
        }
    }
    assert_eq!(
        bearer_429, 10,
        "after 5 uncached bearer JWTs, the next 10 must be refused with 429"
    );

    // Space B's signed-in visitor from another source succeeds without slowdown or refusal.
    let victim = send(
        &w,
        Req::get(&host_b, "/")
            .header("X-Forwarded-For", "203.0.113.21")
            .header("Cookie", &mari_cookie),
    )
    .await;
    assert_eq!(victim.status, 200, "{}", victim.text());
    assert_eq!(victim.text(), "orchard-ok");
}

/// Backlog T-189: unknown well-formed partner keys are budgeted per source and per app before
/// Postgres or the core is asked, answering the same `401`, while valid partners on the same app
/// or another space's app continue unaffected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_flood_of_random_partner_keys_stops_before_db_and_isolates_spaces() {
    assert!(PARTNER_KEY_MISS_PER_SOURCE_PER_MINUTE > 0);
    assert!(PARTNER_KEY_UNKNOWN_PER_APP_PER_MINUTE > 0);
    let w = World::with(Opts {
        lookup_limits: Some(LookupLimitsConfig {
            partner_key_miss_per_source: 4,
            partner_key_unknown_per_app: 8,
            ..LookupLimitsConfig::default()
        }),
        ..Opts::default()
    })
    .await
    .unwrap();

    // Space A with external partner API.
    let acme = w.seed_tenant("acme").await.unwrap();
    let app_a = w.seed_app(&acme, "garden", Access::Platform).await.unwrap();
    let dep_a = w
        .seed_deployment(
            &app_a,
            Env::Live,
            &gateway::files(&[("index.html", b"a")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&app_a, &dep_a).await.unwrap();
    let echo_a = Echo::start().await;
    w.set_upstream(&dep_a, &echo_a.url).await.unwrap();
    let host_a = format!("garden.acme.{APPS_DOMAIN}");
    let (_, key_a) = w
        .create_partner_key_with(
            &app_a,
            CreateAppApiKey {
                name: "Partner A".into(),
                api: "orders".into(),
                scopes: vec!["orders.read".into()],
                rate_limit_per_minute: 60,
                expires_in_days: 30,
            },
        )
        .await
        .unwrap();

    // Space B with external partner API.
    let beta = w.seed_tenant("beta").await.unwrap();
    let app_b = w.seed_app(&beta, "orchard", Access::Platform).await.unwrap();
    let dep_b = w
        .seed_deployment(
            &app_b,
            Env::Live,
            &gateway::files(&[("index.html", b"b")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&app_b, &dep_b).await.unwrap();
    let echo_b = Echo::start().await;
    w.set_upstream(&dep_b, &echo_b.url).await.unwrap();
    let host_b = format!("orchard.beta.{APPS_DOMAIN}");
    let (_, key_b) = w
        .create_partner_key_with(
            &app_b,
            CreateAppApiKey {
                name: "Partner B".into(),
                api: "orders".into(),
                scopes: vec!["orders.read".into()],
                rate_limit_per_minute: 60,
                expires_in_days: 30,
            },
        )
        .await
        .unwrap();

    // Single source floods 20 distinct well-formed unknown keys against Space A.
    let before = w.partner_keys.lookups();
    for _ in 0..20 {
        let bogus = generate_partner_key().secret;
        let r = send(
            &w,
            Req::get(&host_a, "/orders")
                .header("X-Forwarded-For", "198.51.100.13")
                .header("Authorization", &format!("Bearer {bogus}")),
        )
        .await;
        assert_eq!(r.status, 401, "unknown partner key flood must answer 401");
    }
    assert_eq!(
        w.partner_keys.lookups() - before,
        4,
        "only the first 4 misses from one source may reach Postgres"
    );

    // Legitimate partner from another source succeeds on both Space A and Space B.
    let ok_a = send(
        &w,
        Req::get(&host_a, "/orders")
            .header("X-Forwarded-For", "203.0.113.22")
            .header("Authorization", &format!("Bearer {}", key_a.0)),
    )
    .await;
    assert_eq!(ok_a.status, 200, "{}", ok_a.text());
    let ok_b = send(
        &w,
        Req::get(&host_b, "/orders")
            .header("X-Forwarded-For", "203.0.113.22")
            .header("Authorization", &format!("Bearer {}", key_b.0)),
    )
    .await;
    assert_eq!(ok_b.status, 200, "{}", ok_b.text());

    // Distributed flood across several sources fills App A's unknown-key budget (8 total; 4 used).
    for src in 0..3 {
        for _ in 0..3 {
            let bogus = generate_partner_key().secret;
            let r = send(
                &w,
                Req::get(&host_a, "/orders")
                    .header("X-Forwarded-For", &format!("198.51.100.{}", 30 + src))
                    .header("Authorization", &format!("Bearer {bogus}")),
            )
            .await;
            assert_eq!(r.status, 401);
        }
    }
    let after_distributed = w.partner_keys.lookups();
    // A brand-new source sending an unknown key to App A now gets 401 with 0 DB lookups.
    let bogus = generate_partner_key().secret;
    let r = send(
        &w,
        Req::get(&host_a, "/orders")
            .header("X-Forwarded-For", "198.51.100.99")
            .header("Authorization", &format!("Bearer {bogus}")),
    )
    .await;
    assert_eq!(r.status, 401);
    assert_eq!(
        w.partner_keys.lookups(),
        after_distributed,
        "per-app unknown-key budget must stop lookups before Postgres"
    );

    // Space B's app is completely untouched, even with an uncached key lookup.
    w.gw.partner_keys.invalidate_all();
    let ok_b_again = send(
        &w,
        Req::get(&host_b, "/orders")
            .header("X-Forwarded-For", "203.0.113.23")
            .header("Authorization", &format!("Bearer {}", key_b.0)),
    )
    .await;
    assert_eq!(ok_b_again.status, 200, "{}", ok_b_again.text());
}

/// Starts a raw HTTP/1.1 server that keeps a `/warm` connection alive, drops the very next
/// request arriving on that kept connection without answering (simulating the T-101 keep-alive
/// close race), and answers requests on fresh connections with `200 OK` (except `/always-drop`,
/// which drops on fresh connections too).
struct StaleKeepAliveServer {
    url: String,
    hits: Arc<Mutex<HashMap<String, usize>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for StaleKeepAliveServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl StaleKeepAliveServer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits: Arc<Mutex<HashMap<String, usize>>> = Arc::default();
        let h = hits.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let hits = h.clone();
                tokio::spawn(async move {
                    let Some((method1, path1)) = read_request_head(&mut stream).await else {
                        return;
                    };
                    if path1 == "/warm" {
                        let resp =
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\nok";
                        if stream.write_all(resp).await.is_err() {
                            return;
                        }
                        // Wait for the next request on this kept-alive socket, record its path,
                        // and drop the socket without answering (stale keep-alive race).
                        if let Some((_, path2)) = read_request_head(&mut stream).await {
                            *hits.lock().unwrap().entry(path2).or_default() += 1;
                        }
                        return;
                    }
                    *hits.lock().unwrap().entry(path1.clone()).or_default() += 1;
                    if path1 == "/always-drop" {
                        return;
                    }
                    let resp: &[u8] = if method1 == "HEAD" {
                        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    } else {
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                    };
                    let _ = stream.write_all(resp).await;
                });
            }
        });
        Self {
            url: format!("http://{addr}"),
            hits,
            task,
        }
    }

    fn hits_of(&self, path: &str) -> usize {
        self.hits.lock().unwrap().get(path).copied().unwrap_or(0)
    }
}

/// Reads an HTTP/1.1 request head (and any declared Content-Length body) from `stream` and
/// returns its `(method, target)`.
async fn read_request_head(stream: &mut tokio::net::TcpStream) -> Option<(String, String)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > 64 * 1024 {
            return None;
        }
    };
    let head = std::str::from_utf8(&buf[..head_end]).ok()?;
    let first_line = head.lines().next()?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let content_len: usize = head
        .lines()
        .skip(1)
        .find_map(|line| {
            let (name, val) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| val.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    let mut have_body = buf.len() - head_end;
    while have_body < content_len {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        have_body += n;
    }
    Some((method, path))
}

/// Backlog T-101: when a kept-alive connection closes before answering, safe idempotent bodyless
/// requests (`GET`, `HEAD`, `OPTIONS`) retry ONCE on a fresh connection, while requests with side
/// effects (`POST`, `PUT`, `PATCH`, `DELETE`) or a body are NEVER sent twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kept_connection_close_retries_only_safe_bodyless_requests_once() {
    let w = World::new().await.unwrap();
    let upstream = StaleKeepAliveServer::start().await;
    let t = w.seed_tenant("acme").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, "garden", Access::Public).await.unwrap();
    let d = w
        .seed_deployment(
            &a,
            Env::Live,
            &gateway::files(&[("index.html", b"hi")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&a, &d).await.unwrap();
    w.set_upstream(&d, &upstream.url).await.unwrap();
    let host = format!("garden.acme.{APPS_DOMAIN}");

    // Safe, idempotent bodyless methods retry once on a fresh connection and succeed.
    for (method, path) in [
        ("GET", "/safe-get"),
        ("HEAD", "/safe-head"),
        ("OPTIONS", "/safe-options"),
    ] {
        assert_eq!(send(&w, Req::get(&host, "/warm")).await.status, 200);
        let r = send(&w, Req::new(method, &host, path)).await;
        assert_eq!(r.status, 200, "{method} {path}: {}", r.text());
        assert_eq!(
            upstream.hits_of(path),
            2,
            "{method} {path} should hit kept socket once + fresh retry once"
        );
    }

    // At most ONE retry: if the fresh connection also drops, return 502 after 2 total attempts.
    assert_eq!(send(&w, Req::get(&host, "/warm")).await.status, 200);
    let r = send(&w, Req::get(&host, "/always-drop")).await;
    assert_eq!(r.status, 502);
    assert_eq!(upstream.hits_of("/always-drop"), 2);

    // Side-effecting methods (with or without a body) and GET with a body are NEVER sent twice.
    let never_retry = [
        Req::post(&host, "/post-empty"),
        Req::post(&host, "/post-body").body(b"charge-once".to_vec()),
        Req::new("PUT", &host, "/put-empty"),
        Req::new("PATCH", &host, "/patch-empty"),
        Req::new("DELETE", &host, "/delete-empty"),
        Req::get(&host, "/get-body").body(b"payload".to_vec()),
    ];
    for req in never_retry {
        let path = req.target.clone();
        let label = req.label();
        assert_eq!(send(&w, Req::get(&host, "/warm")).await.status, 200);
        let r = send(&w, req).await;
        assert_eq!(r.status, 502, "{label} must fail with 502 instead of retrying");
        assert_eq!(
            upstream.hits_of(&path),
            1,
            "{label} was sent more than once"
        );
    }
}

/// Backlog P-92: a request with a body to a sandbox whose instance stopped within `READY_TTL`
/// checks the cached address with one TCP connect, forgets it, wakes the sandbox, and delivers
/// the body once (200 OK instead of 502).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_with_a_body_wakes_a_sandbox_stopped_within_ready_ttl() {
    use axum::body::Body;
    use axum::extract::Request;
    use axum::response::Response;

    let bodies: Arc<Mutex<Vec<usize>>> = Arc::default();
    let b = bodies.clone();
    let router = axum::Router::new().fallback(move |req: Request| {
        let b = b.clone();
        async move {
            if req.uri().path() == "/upload" {
                let bytes = axum::body::to_bytes(req.into_body(), 1 << 20)
                    .await
                    .unwrap();
                b.lock().unwrap().push(bytes.len());
            }
            Response::new(Body::from("ok"))
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let w = World::new().await.unwrap();
    let t = w.seed_tenant("acme").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, "garden", Access::Public).await.unwrap();
    let d = w
        .seed_node_deployment(&a, Env::Live, &app_url)
        .await
        .unwrap();
    w.set_live(&a, &d).await.unwrap();
    let host = format!("garden.acme.{APPS_DOMAIN}");

    // Warm the ready cache with the running sandbox's address.
    assert_eq!(send(&w, Req::get(&host, "/")).await.status, 200);
    assert_eq!(w.gw.sandboxes.cached_answers(), 1);

    // Stop the instance WITHOUT waiting for READY_TTL to expire, then immediately POST a body.
    w.stop_instance(&d).await.unwrap();
    let r = send(&w, Req::post(&host, "/upload").body(vec![b'x'; 256])).await;
    assert_eq!(r.status, 200, "POST with body got {} {}", r.status, r.text());
    assert_eq!(*bodies.lock().unwrap(), vec![256]);
    server.abort();
}
