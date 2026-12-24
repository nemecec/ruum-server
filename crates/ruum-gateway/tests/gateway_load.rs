//! End-to-end tests for card GATEWAY-LOAD:
//! - G1A-3, T-189: only host names, cookies, bearer tokens and partner keys that are not valid
//!   count toward the limit of their source; a source over it gets `429`, and nobody else does
//! - T-101: one fresh-connection retry for safe, idempotent bodyless requests after a kept
//!   connection closes before one byte of an answer; other requests are never sent twice
//! - P-92: a request with a body probes a cached ready address before consuming its body and
//!   wakes a sandbox stopped within `READY_TTL`

mod support;

use support::*;

use ruum_core::apps::apis::{CreateAppApiKey, generate_partner_key};
use ruum_gateway::core_api::CHECK_TTL;
use ruum_gateway::lookup_limits::LookupLimitsConfig;
use ruum_testkit::gateway::{self, Access, App, Echo, Env, GatewayWorld, Req, Resp, Tenant, User};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const T: Duration = Duration::from_secs(20);
/// The address of the flood, and one of nobody else.
const FLOOD: &str = "198.51.100.10";
const CLEAN: &str = "203.0.113.20";

async fn send(w: &World, req: Req) -> Resp {
    gateway::http::send(w.gateway, &req, T)
        .await
        .expect("the gateway answers")
}

async fn send_from(w: &World, from: &str, req: Req) -> Resp {
    send(w, req.header("X-Forwarded-For", from)).await
}

async fn world(limits: LookupLimitsConfig) -> World {
    World::with(Opts {
        lookup_limits: Some(limits),
        ..Opts::default()
    })
    .await
    .unwrap()
}

/// A live app with one page, and its host.
async fn app(w: &World, t: &Tenant, slugs: (&str, &str), access: Access) -> (App, String) {
    let a = w.seed_app(t, slugs.1, access).await.unwrap();
    let page = gateway::files(&[("index.html", b"hi")]);
    let d = w.seed_deployment(&a, Env::Live, &page, None).await.unwrap();
    w.set_live(&a, &d).await.unwrap();
    (a, format!("{}.{}.{APPS_DOMAIN}", slugs.1, slugs.0))
}

async fn public_app(w: &World, tenant: &str, slug: &str) -> (Tenant, App, String) {
    let t = w.seed_tenant(tenant).await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let (a, host) = app(w, &t, (tenant, slug), Access::Public).await;
    (t, a, host)
}

/// The cookie of a new app session of `user`, who signed in from `from`.
async fn signed_in(w: &World, user: &User, host: &str, from: &str) -> String {
    let (target, nonce) = code_for(w, user, host).await;
    let callback = Req::get(host, &target).header("Cookie", &format!("__Host-ruum_auth={nonce}"));
    let r = send_from(w, from, callback).await;
    let session = cookie_value(&r, "__Host-ruum_app").expect("session cookie");
    format!("__Host-ruum_app={session}")
}

/// The answer of a limit: `429`, when to try again, and a page that helps.
fn assert_limited(r: &Resp) {
    assert_eq!(r.status, 429, "{}", r.text());
    let retry: u64 = r.header("retry-after").unwrap().parse().unwrap();
    assert!((1..=61).contains(&retry), "{retry}");
    assert!(r.text().contains("you stay signed in"), "{}", r.text());
    assert!(r.text().contains("try again</a>"), "{}", r.text());
}

/// Sends `n` requests one after another; the first `free` get `status`, all others are limited.
async fn flood(w: &World, n: usize, free: usize, status: u16, req: impl Fn(usize) -> Req) {
    for i in 0..n {
        let r = send_from(w, FLOOD, req(i)).await;
        if i < free {
            assert_eq!(r.status, status, "{i}: {}", r.text());
        } else {
            assert_limited(&r);
        }
    }
}

fn bogus_cookie(host: &str, i: usize) -> Req {
    Req::get(host, "/").header("Cookie", &format!("__Host-ruum_app=bogus-{i}"))
}

fn with_key(host: &str, key: &str) -> Req {
    Req::get(host, "/orders").header("Authorization", &format!("Bearer {key}"))
}

/// Backlog G1A-3: a flood of new unknown host names from one source stops before Postgres is
/// asked, while another space's visitor from another source still reaches its app immediately.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_flood_of_new_host_names_from_one_source_does_not_affect_another_space() {
    let w = world(LookupLimitsConfig {
        hosts: 6,
        ..LookupLimitsConfig::default()
    })
    .await;
    let (_, _, host_b) = public_app(&w, "beta", "orchard").await;
    let before = w.hosts.lookups();
    let ghost = |i| Req::get(&format!("ghost{i}.acme.{APPS_DOMAIN}"), "/");
    flood(&w, 20, 6, 404, ghost).await;
    assert_eq!(w.hosts.lookups() - before, 6, "lookups in Postgres");
    // Another space's visitor from another source reaches its app (even uncached).
    let r = send_from(&w, CLEAN, Req::get(&host_b, "/")).await;
    assert_eq!(r.status, 200, "{}", r.text());
}

/// Backlog G1A-3: a flood of random cookies or bearer tokens from one source is limited before the
/// core is asked; other visitors, in another space and in the same app, still get their pages.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_flood_of_random_cookies_or_bearers_does_not_affect_others() {
    let w = world(LookupLimitsConfig {
        sessions: 5,
        bearers: 5,
        ..LookupLimitsConfig::default()
    })
    .await;
    let (_, _, host_a) = public_app(&w, "acme", "garden").await;
    let (beta, _, host_b) = public_app(&w, "beta", "orchard").await;
    let mari = w.seed_user(&beta, "mari").await.unwrap();
    let mari = signed_in(&w, &mari, &host_b, CLEAN).await;
    flood(&w, 15, 5, 200, |i| bogus_cookie(&host_a, i)).await;
    let jwt = |i| format!("Bearer eyJhbGciOiJub25lIn0.eyJzdWIiOiJ4In0.sig{i}");
    let bearer = |i| Req::get(&host_a, "/").header("Authorization", &jwt(i));
    flood(&w, 15, 5, 200, bearer).await;
    let r = send_from(&w, CLEAN, Req::get(&host_b, "/").header("Cookie", &mari)).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = send_from(&w, CLEAN, Req::get(&host_a, "/")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    // A visitor without a cookie behind the address of the flood needs no lookup of one.
    let r = send_from(&w, FLOOD, Req::get(&host_a, "/")).await;
    assert_eq!(r.status, 200, "{}", r.text());
}

/// An office behind one address: 50 signed-in visitors over several lifetimes of the caches use up
/// nothing, with a limit far below their number. Then somebody at the same address floods: they
/// all go on, and a visitor who is new to this replica gets a page that says what to do, with a
/// session that is still good.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fifty_visitors_behind_one_address_are_never_refused() {
    let window = Duration::from_secs(12);
    let w = Arc::new(
        world(LookupLimitsConfig {
            window,
            hosts: 3,
            sessions: 3,
            bearers: 3,
            known_ttl: Duration::from_secs(600),
            ..LookupLimitsConfig::default()
        })
        .await,
    );
    let t = w.seed_tenant("acme").await.unwrap();
    let (a, host) = app(&w, &t, ("acme", "garden"), Access::Platform).await;
    let mut cookies = Vec::new();
    for i in 0..50 {
        let user = w.seed_user(&t, &format!("v{i}")).await.unwrap();
        w.grant(&user, &a, &gateway::Relation::View).await.unwrap();
        cookies.push(signed_in(&w, &user, &host, FLOOD).await);
    }
    let all = async |when: &str| {
        let calls = cookies.iter().map(|c| {
            let req = Req::get(&host, "/").header("Cookie", c);
            send_from(&w, FLOOD, req)
        });
        for r in futures::future::join_all(calls).await {
            assert_eq!(r.status, 200, "{when}: {}", r.text());
        }
    };
    let past_the_caches = CHECK_TTL + Duration::from_millis(200);
    for round in 0..3 {
        all(&format!("round {round}")).await;
        tokio::time::sleep(past_the_caches).await;
    }
    // Somebody new, whom this replica has not seen: the same database, another gateway's sign-in.
    let new = w.seed_user(&t, "new").await.unwrap();
    w.grant(&new, &a, &gateway::Relation::View).await.unwrap();
    let new = signed_in(&w, &new, &host, CLEAN).await;
    w.gw.lookup_limits.forget_valid();
    all("before the flood").await;
    // Bad cookies are sent to the sign-in; the fourth is over the limit.
    flood(&w, 6, 3, 302, |i| bogus_cookie(&host, i)).await;
    tokio::time::sleep(past_the_caches).await;
    all("during the flood").await;
    let page = || Req::get(&host, "/").header("Cookie", &new);
    assert_limited(&send_from(&w, FLOOD, page()).await);
    // The same session from elsewhere, and from here after the time.
    tokio::time::sleep(window).await;
    let r = send_from(&w, FLOOD, page()).await;
    assert_eq!(r.status, 200, "{}", r.text());
}

/// Many people behind one address sign out at a replica that has not seen them: that uses up
/// nothing. Bad cookies at the sign-out count, and a limited sign-out does not end the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sign_outs_of_good_sessions_do_not_count() {
    let w = world(LookupLimitsConfig {
        sessions: 3,
        ..LookupLimitsConfig::default()
    })
    .await;
    let t = w.seed_tenant("acme").await.unwrap();
    let (a, host) = app(&w, &t, ("acme", "garden"), Access::Platform).await;
    let mut cookies = Vec::new();
    for i in 0..10 {
        let user = w.seed_user(&t, &format!("v{i}")).await.unwrap();
        w.grant(&user, &a, &gateway::Relation::View).await.unwrap();
        cookies.push(signed_in(&w, &user, &host, CLEAN).await);
    }
    let logout = |cookie: &str| Req::post(&host, "/.ruum/v1/auth/logout").header("Cookie", cookie);
    let page = |cookie: &str| Req::get(&host, "/").header("Cookie", cookie);
    w.gw.lookup_limits.forget_valid();
    let (last, rest) = cookies.split_last().unwrap();
    let (new, rest) = rest.split_last().unwrap();
    for (i, c) in rest.iter().enumerate() {
        assert_eq!(send_from(&w, FLOOD, logout(c)).await.status, 204);
        // It ended. (This question counts, so each has an address of its own.)
        let from = format!("192.0.2.{i}");
        assert_eq!(send_from(&w, &from, page(c)).await.status, 302);
    }
    // A visitor who is new to this replica is not refused.
    let r = send_from(&w, FLOOD, page(new)).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let bad = |i| logout(&format!("__Host-ruum_app=bogus-{i}"));
    flood(&w, 5, 3, 204, bad).await;
    assert_limited(&send_from(&w, FLOOD, logout(last)).await);
    assert_eq!(send_from(&w, CLEAN, page(last)).await.status, 200);
}

/// The press of "Report a problem" from an address over its limit says so, and the press after the
/// time goes on with the page.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_limited_press_of_the_report_button_says_so() {
    let window = Duration::from_secs(5);
    let w = world(LookupLimitsConfig {
        window,
        sessions: 2,
        ..LookupLimitsConfig::default()
    })
    .await;
    let (t, _, host) = public_app(&w, "acme", "garden").await;
    let user = w.seed_user(&t, "mari").await.unwrap();
    let cookie = signed_in(&w, &user, &host, CLEAN).await;
    w.gw.lookup_limits.forget_valid();
    flood(&w, 3, 2, 200, |i| bogus_cookie(&host, i)).await;
    let page = "p".repeat(43);
    let press = Req::post(&host, "/.ruum/v1/reports/open")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-Dest", "document")
        .header("Cookie", &cookie)
        .body(format!("page={page}&traces="));
    let r = send_from(&w, FLOOD, press).await;
    assert_eq!(r.status, 429, "{}", r.text());
    let retry: u64 = r.header("retry-after").unwrap().parse().unwrap();
    assert!((1..=6).contains(&retry), "{retry}");
    assert!(r.text().contains("in the app again"), "{}", r.text());
    // The address of a form has nothing to show for a link.
    assert!(!r.text().contains("try again</a>"), "{}", r.text());
    tokio::time::sleep(window).await;
    press_report(w.gateway, &host, &cookie, FLOOD, &page, "").await;
}

/// People of an app that makes its own bearer tokens: the core knows none of these, but each counts
/// once, however often it is looked up. So 50 of them behind one address go on over several
/// lifetimes of the cache with a limit just above their number.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fifty_visitors_with_tokens_of_the_apps_own_are_not_refused() {
    let w = world(LookupLimitsConfig {
        bearers: 51,
        ..LookupLimitsConfig::default()
    })
    .await;
    let (_, _, host) = public_app(&w, "acme", "garden").await;
    for round in 0..3 {
        let calls = (0..50).map(|i| {
            let token = format!("Bearer eyJhbGciOiJub25lIn0.eyJzdWIiOiJ4In0.sig{i}");
            send_from(
                &w,
                FLOOD,
                Req::get(&host, "/").header("Authorization", &token),
            )
        });
        for r in futures::future::join_all(calls).await {
            assert_eq!(r.status, 200, "round {round}: {}", r.text());
        }
        tokio::time::sleep(CHECK_TTL + Duration::from_millis(200)).await;
    }
}

/// Backlog T-189: unknown partner keys stop before Postgres and the core with `429`, never the
/// `401` of a bad key. A flood from many sources against one app does not refuse the app's real
/// partners: not from a clean source, and not one that already worked from the flood's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_flood_of_random_partner_keys_does_not_refuse_real_partners() {
    let w = world(LookupLimitsConfig {
        partner_keys: 4,
        ..LookupLimitsConfig::default()
    })
    .await;
    let mut apps = Vec::new();
    for slugs in [("acme", "garden"), ("beta", "orchard")] {
        let t = w.seed_tenant(slugs.0).await.unwrap();
        let a = w.seed_app(&t, slugs.1, Access::Platform).await.unwrap();
        let page = gateway::files(&[("index.html", b"a")]);
        let d = w.seed_deployment(&a, Env::Live, &page, None).await.unwrap();
        w.set_live(&a, &d).await.unwrap();
        let echo = Echo::start().await;
        w.set_upstream(&d, &echo.url).await.unwrap();
        let mut keys = Vec::new();
        for name in ["one", "two"] {
            let made = CreateAppApiKey {
                name: name.into(),
                api: "orders".into(),
                scopes: vec!["orders.read".into()],
                rate_limit_per_minute: 60,
                expires_in_days: 30,
            };
            keys.push(w.create_partner_key_with(&a, made).await.unwrap().1);
        }
        apps.push((format!("{}.{}.{APPS_DOMAIN}", slugs.1, slugs.0), keys, echo));
    }
    let (host_a, keys_a, _echo_a) = &apps[0];
    let (host_b, keys_b, _echo_b) = &apps[1];
    let good = async |from: &str, host: &str, key: &str| {
        let r = send_from(&w, from, with_key(host, key)).await;
        assert_eq!(r.status, 200, "{from} {host}: {}", r.text());
    };
    good(FLOOD, host_a, &keys_a[0].0).await;

    let before = w.partner_keys.lookups();
    let bogus = |_| with_key(host_a, &generate_partner_key().secret);
    flood(&w, 20, 4, 401, bogus).await;
    assert_eq!(w.partner_keys.lookups() - before, 4, "lookups in Postgres");
    // Many other sources, each over its own limit.
    for source in 0..30 {
        let from = format!("192.0.2.{source}");
        for i in 0..5 {
            let r = send_from(&w, &from, bogus(i)).await;
            assert_eq!(r.status, if i < 4 { 401 } else { 429 });
        }
    }
    w.gw.partner_keys.invalidate_all();
    // The second key was never used before.
    good(CLEAN, host_a, &keys_a[1].0).await;
    good(CLEAN, host_b, &keys_b[0].0).await;
    good(FLOOD, host_a, &keys_a[0].0).await;
    // A good key that nobody used before, from the flood's address: not told that it is bad.
    assert_limited(&send_from(&w, FLOOD, with_key(host_b, &keys_b[1].0)).await);
}

/// Starts a raw HTTP/1.1 server that keeps a `/warm` connection alive, drops the very next
/// request arriving on that kept connection without answering (simulating the T-101 keep-alive
/// close race), and answers requests on fresh connections with `200 OK` (except `/always-drop`,
/// which drops on fresh connections too, and `/part`, whose answer ends inside its head).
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
                            if path2 == "/part" {
                                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nCont").await;
                            }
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

    // An answer that began: the app worked on the request, so it is not sent again.
    assert_eq!(send(&w, Req::get(&host, "/warm")).await.status, 200);
    let r = send(&w, Req::get(&host, "/part")).await;
    assert_eq!(r.status, 502);
    assert_eq!(upstream.hits_of("/part"), 1);

    // A new connection that the app closes is no race with a kept one: not sent again.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let before = upstream.hits_of("/always-drop");
    let r = send(&w, Req::get(&host, "/always-drop")).await;
    assert_eq!(r.status, 502);
    assert_eq!(upstream.hits_of("/always-drop"), before + 1);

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
        assert_eq!(
            r.status, 502,
            "{label} must fail with 502 instead of retrying"
        );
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
    assert_eq!(
        r.status,
        200,
        "POST with body got {} {}",
        r.status,
        r.text()
    );
    assert_eq!(*bodies.lock().unwrap(), vec![256]);
    server.abort();
}
