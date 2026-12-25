//! What an app can and cannot do with the part of its origin that is the gateway's (card
//! GATEWAY-3): the sign-in code, the cookies, the paths, the time of an upload, the encoded paths of
//! static sites and the app's own report switch. The browser's part (a window and a service worker
//! that wait for the code, the history) is in `web/e2e/appOrigin.e2e.ts`.

mod support;

use support::*;

use axum::body::Body;
use axum::extract::Request;
use ruum_core::apps::settings::{SettingsInput, WidgetInput};
use ruum_gateway::proxy::ProxyConfig;
use ruum_testkit::gateway::{self, Access, Env, GatewayWorld, Req, Resp};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const T: Duration = Duration::from_secs(20);

async fn send(w: &World, req: Req) -> Resp {
    gateway::http::send(w.gateway, &req, T)
        .await
        .expect("the gateway answers")
}

/// What reached the app: the request target and the `Cookie` header.
type Seen = Arc<Mutex<Vec<(String, Option<Vec<u8>>)>>>;

/// An app that notes every request. `/sum` reads the body and answers its length, `/never` reads it
/// and never answers, `/deaf` reads nothing and never answers.
async fn noting_app() -> (String, Seen) {
    let seen = Seen::default();
    let notes = seen.clone();
    let router = axum::Router::new().fallback(move |req: Request| {
        notes.lock().unwrap().push((
            req.uri().to_string(),
            req.headers().get("cookie").map(|v| v.as_bytes().to_vec()),
        ));
        async move {
            match req.uri().path().to_string().as_str() {
                "/sum" => match axum::body::to_bytes(req.into_body(), usize::MAX).await {
                    Ok(b) => b.len().to_string(),
                    Err(_) => "cut".into(),
                },
                "/never" => {
                    let _ = axum::body::to_bytes(req.into_body(), usize::MAX).await;
                    futures::future::pending().await
                }
                "/deaf" => {
                    let _body: Body = req.into_body();
                    futures::future::pending().await
                }
                _ => "app".into(),
            }
        }
    });
    let listener = listen().await;
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (url, seen)
}

/// A public app of a new tenant that `url` answers for; its host.
async fn public_sandbox(w: &World, url: &str) -> String {
    let t = w.seed_tenant("acme").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, "garden", Access::Public).await.unwrap();
    let d = w.seed_node_deployment(&a, Env::Live, url).await.unwrap();
    w.set_live(&a, &d).await.unwrap();
    format!("garden.acme.{APPS_DOMAIN}")
}

// ---------------------------------------------------------------------------- the sign-in code

/// Posts the code and the state of a callback target, as the platform's page does (from another
/// site, so without cookies); the cookie that the answer sets.
async fn post_code(w: &World, host: &str, target: &str) -> String {
    let form = target.split_once('?').unwrap().1;
    let req = Req::post(host, "/.ruum/v1/auth/callback")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Origin", "null")
        .body(form);
    let r = send(w, req).await;
    assert_eq!(r.status, 303, "{}", r.text());
    // The next address has no code in it.
    assert_eq!(r.header("location"), Some("/.ruum/v1/auth/callback"));
    let raw = r.set_cookies().join("\n");
    for rule in [
        "__Host-ruum_code=",
        "; HttpOnly",
        "; Secure",
        "; Max-Age=60",
        "=Lax",
    ] {
        assert!(raw.contains(rule), "{raw}");
    }
    let value = cookie_value(&r, "__Host-ruum_code").unwrap();
    format!("__Host-ruum_code={value}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sign_in_never_has_its_code_in_an_address() {
    let w = World::new().await.unwrap();
    let (_, _, u, host) = app_scene(&w).await;
    let start = w
        .gateway_get(&host, "/.ruum/v1/auth/start?return_to=/x", None)
        .await
        .unwrap();
    let nonce = cookie_value(&start, "__Host-ruum_auth").unwrap();
    // The platform's page posts the code: nothing of it is in a header.
    let secret = w
        .platform_session(World::user_id(&u).unwrap())
        .await
        .unwrap();
    let r = w
        .http
        .get(start.header("location").unwrap())
        .header("Cookie", format!("ruum_session={secret}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let headers = format!("{:?}", r.headers());
    assert!(r.headers().get("location").is_none());
    assert!(headers.contains("no-store") && headers.contains("frame-ancestors 'none'"));
    let page = r.text().await.unwrap();
    let action = format!("<form method=\"post\" action=\"https://{host}/.ruum/v1/auth/callback\">");
    assert!(page.contains(&action), "{page}");
    let value = |name: &str| {
        let (_, rest) = page
            .split_once(&format!("name=\"{name}\" value=\""))
            .unwrap();
        rest.split_once('"').unwrap().0.to_string()
    };
    let (code, state) = (value("code"), value("state"));
    assert!(!headers.contains(&code));

    // The gateway keeps it in a cookie and takes it once, with the nonce of this browser.
    let target = format!("/callback?code={code}&state={state}");
    let cookie = post_code(&w, &host, &target).await;
    let cookies = format!("{cookie}; __Host-ruum_auth={nonce}");
    let callback = "/.ruum/v1/auth/callback";
    let r = w
        .gateway_get(&host, callback, Some(&cookies))
        .await
        .unwrap();
    assert_eq!((r.status, r.header("location")), (302, Some("/x")));
    assert!(has_session(&r));
    assert_eq!(cookie_value(&r, "__Host-ruum_code").as_deref(), Some(""));
    let r = w
        .gateway_get(&host, callback, Some(&cookies))
        .await
        .unwrap();
    assert_eq!(r.status, 400, "a replayed code");

    // A body that is no code sets no cookie.
    for body in [
        "",
        "code=x&state=y",
        &format!("code={code}"),
        &format!("code={code}&state=a%3Bb"),
        &format!("code={code}&state={}", "s".repeat(5000)),
    ] {
        let r = send(&w, Req::post(&host, callback).body(body)).await;
        assert_eq!(r.status, 400, "{body}");
        assert!(r.set_cookies().is_empty(), "{body}");
    }
    assert_eq!(
        w.gateway_get(&host, callback, None).await.unwrap().status,
        400
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_callback_spends_its_code() {
    let w = World::new().await.unwrap();
    let (_, _, u, host) = app_scene(&w).await;
    let callback = "/.ruum/v1/auth/callback";
    // The visitor's browser has no nonce, or another one, or the state is cut off. Whoever has the
    // code all the same cannot use it any more, also not with the right nonce.
    let other = format!("__Host-ruum_auth={}", "A".repeat(43));
    for (cookie, state) in [("", true), (other.as_str(), true), ("", false)] {
        let (target, nonce) = code_for(&w, &u, &host).await;
        let code = post_code(&w, &host, &target).await;
        let sent = if state {
            code.clone()
        } else {
            code.rsplit_once('.').unwrap().0.to_string()
        };
        let r = w
            .gateway_get(&host, callback, Some(&format!("{sent}; {cookie}")))
            .await
            .unwrap();
        assert_eq!(r.status, 400, "{cookie:?} {state}");
        let right = format!("{code}; __Host-ruum_auth={nonce}");
        let r = w.gateway_get(&host, callback, Some(&right)).await.unwrap();
        assert_eq!(r.status, 400, "the code was not spent: {cookie:?} {state}");
        assert!(!has_session(&r));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_state_does_not_show_its_nonce() {
    use base64::Engine as _;
    let w = World::new().await.unwrap();
    let (_, _, _, host) = app_scene(&w).await;
    let start = w
        .gateway_get(&host, "/.ruum/v1/auth/start?return_to=/", None)
        .await
        .unwrap();
    let nonce = cookie_value(&start, "__Host-ruum_auth").unwrap();
    let login = url::Url::parse(start.header("location").unwrap()).unwrap();
    let state = login
        .query_pairs()
        .find(|(k, _)| k == "app_state")
        .unwrap()
        .1
        .into_owned();
    for part in state.split('.') {
        let text = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(part)
            .unwrap_or_default();
        assert!(!String::from_utf8_lossy(&text).contains(&nonce));
        assert!(!part.contains(&nonce));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_service_worker_never_gets_the_whole_origin() {
    let w = World::new().await.unwrap();
    let (url, seen) = noting_app().await;
    let host = public_sandbox(&w, &url).await;
    let script = |path: &str| Req::get(&host, path).header("Service-Worker", "script");
    for path in ["/sw.js", "/a%2Fsw.js", "/.ruum/v1/script.js"] {
        let r = send(&w, script(path)).await;
        // The gateway's own script, which takes the place of a worker from before this rule.
        assert_eq!(r.status, 200, "{path}");
        assert_eq!(
            r.header("content-type"),
            Some("text/javascript; charset=utf-8")
        );
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert!(r.header("service-worker-allowed").is_none());
        let script = r.text();
        assert!(script.contains("skipWaiting()") && script.contains("registration.unregister()"));
        assert!(!script.contains("'fetch'"), "{script}");
    }
    assert!(seen.lock().unwrap().is_empty());
    // In a folder, and the same file for a page.
    assert_eq!(send(&w, script("/app/sw.js")).await.text(), "app");
    assert_eq!(send(&w, Req::get(&host, "/sw.js")).await.text(), "app");
    assert_eq!(
        send(&w, Req::get(&host, "/.ruum/v1/script.js"))
            .await
            .status,
        200
    );
}

// ---------------------------------------------------------------------------- cookies

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cookie_that_is_not_ascii_does_not_lock_the_visitor_out() {
    let w = World::new().await.unwrap();
    let (_, app, u, host) = app_scene(&w).await;
    let (url, seen) = noting_app().await;
    let d = w.seed_node_deployment(&app, Env::Live, &url).await.unwrap();
    w.set_live(&app, &d).await.unwrap();
    // The sign-in, then a page, with the cookies in one header and in two.
    for join in [true, false] {
        let with = |req: Req, cookie: &str| {
            if join {
                req.header("Cookie", &format!("nimi=Jüri; {cookie}; x=1"))
            } else {
                req.header("Cookie", "nimi=Jüri")
                    .header("Cookie", &format!("{cookie}; x=1"))
            }
        };
        let (target, nonce) = code_for(&w, &u, &host).await;
        let nonce = format!("__Host-ruum_auth={nonce}");
        let r = send(&w, with(Req::get(&host, &target), &nonce)).await;
        assert_eq!(r.status, 302, "{}", r.text());
        let session = cookie_value(&r, "__Host-ruum_app").expect("a session");
        let session = format!("__Host-ruum_app={session}");
        let r = send(&w, with(Req::get(&host, "/page"), &session)).await;
        assert_eq!(r.text(), "app", "{}", r.status);
        let (_, cookie) = seen.lock().unwrap().pop().unwrap();
        assert_eq!(cookie.unwrap(), "nimi=Jüri; x=1".as_bytes());
    }
}

// ---------------------------------------------------------------------------- paths

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_app_gets_the_path_that_the_gateway_checked() {
    let w = World::new().await.unwrap();
    let (url, seen) = noting_app().await;
    let host = public_sandbox(&w, &url).await;
    for target in [
        "/x/../.ruum/v1/x",
        "/x/%2e%2e/.ruum/v1/x",
        "/x/.%2E/.ruum/v1/x",
        "/x\\..\\.ruum/v1/x",
        "/x%2f..%2f.ruum/v1/x",
    ] {
        let r = send(&w, Req::get(&host, target)).await;
        assert_eq!(r.status, 400, "{target}");
    }
    assert_eq!(send(&w, Req::new("OPTIONS", &host, "*")).await.status, 400);
    for target in [
        "/.ruum/v1/x",
        "/%2eruum/v1/x",
        "/.RUUM/v1/x",
        "//.ruum/v1/x",
        "/.ruum%2fv1/x",
        "/%2eruum-report/v1/session",
    ] {
        let r = send(&w, Req::get(&host, target)).await;
        assert_eq!(r.status, 404, "{target}");
    }
    assert!(seen.lock().unwrap().is_empty(), "{seen:?}");
    for target in ["/a%2Fb", "//a", "/a//b", "/a%7Eb?q=../x", "/..;/x", "/a|b"] {
        let r = send(&w, Req::get(&host, target)).await;
        assert_eq!(r.text(), "app", "{target}: {}", r.status);
        assert_eq!(seen.lock().unwrap().pop().unwrap().0, target);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn static_files_with_encoded_names_are_served() {
    let w = World::new().await.unwrap();
    let t = w.seed_tenant("acme").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, "garden", Access::Public).await.unwrap();
    let files = gateway::files(&[
        ("index.html", b"spa"),
        ("pildid/köök.jpg", b"pilt"),
        ("Hinnakiri 2027.pdf", b"hinnad"),
        ("toad/õu/index.html", b"yard"),
    ]);
    let d = w
        .seed_deployment(&a, Env::Live, &files, Some("index.html"))
        .await
        .unwrap();
    w.set_live(&a, &d).await.unwrap();
    let host = format!("garden.acme.{APPS_DOMAIN}");
    for (path, want) in [
        ("/pildid/k%C3%B6%C3%B6k.jpg", "pilt"),
        ("/pildid/k%c3%b6%c3%b6k.jpg", "pilt"),
        ("/Hinnakiri%202027.pdf", "hinnad"),
        ("/toad/%C3%B5u/", "yard"),
    ] {
        let r = send(&w, Req::get(&host, path)).await;
        assert_eq!((r.status, r.text().as_ref()), (200, want), "{path}");
    }
    // A reload inside a single-page app.
    let navigate = |path: &str| Req::get(&host, path).header("Sec-Fetch-Mode", "navigate");
    let r = send(&w, navigate("/otsing/k%C3%B6%C3%B6k")).await;
    assert_eq!((r.status, r.text().as_ref()), (200, "spa"));
    // Everything else that an encoding can hide is refused, also as a navigation.
    for path in [
        "/pildid%2Fk%C3%B6%C3%B6k.jpg",
        "/pildid%5Ck%C3%B6%C3%B6k.jpg",
        "/%25",
        "/%252e%252e/x",
        "/%C3",
        "/%zz",
        "/x%00",
        "/x%0a",
        "/pildid/%2e%2e/index.html",
    ] {
        let r = send(&w, navigate(path)).await;
        assert_eq!(r.status, 400, "{path}");
    }
}

// ---------------------------------------------------------------------------- uploads

/// Uploads `parts` pieces of `piece` bytes to `path`, one each `pause`, and nothing after the first
/// `stop` pieces; the status and the body of the answer, and the time until its head came.
async fn upload(
    w: &World,
    host: &str,
    path: &str,
    (parts, piece): (usize, usize),
    pause: Duration,
    stop: usize,
) -> (String, String, Duration) {
    let started = Instant::now();
    let s = TcpStream::connect(w.gateway).await.unwrap();
    let (mut read, mut write) = s.into_split();
    let length = parts * piece;
    let head = format!("POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {length}\r\n\r\n");
    write.write_all(head.as_bytes()).await.unwrap();
    let sender = tokio::spawn(async move {
        for _ in 0..parts.min(stop) {
            tokio::time::sleep(pause).await;
            if write.write_all(&vec![b'x'; piece]).await.is_err() {
                break;
            }
        }
        // The connection stays open for the answer.
        tokio::time::sleep(T).await;
    });
    let mut all = Vec::new();
    let mut b = [0u8; 4096];
    let mut head_at = None;
    loop {
        let text = String::from_utf8_lossy(&all).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let took = *head_at.get_or_insert_with(|| started.elapsed());
            // A page of the gateway has a length; the app's answer comes in chunks.
            let head = head.to_ascii_lowercase();
            let length: Option<usize> = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length: ")?.parse().ok());
            let whole = match length {
                Some(n) => (body.len() >= n).then(|| body.to_string()),
                None => body
                    .strip_suffix("\r\n0\r\n\r\n")
                    .and_then(|b| b.split_once("\r\n"))
                    .map(|(_, chunk)| chunk.to_string()),
            };
            if let Some(whole) = whole {
                sender.abort();
                return (text[9..12].to_string(), whole, took);
            }
        }
        let n = tokio::time::timeout(T, read.read(&mut b))
            .await
            .expect("an answer")
            .expect("an answer");
        assert!(n > 0, "closed without an answer: {text}");
        all.extend_from_slice(&b[..n]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_time_of_an_upload_is_not_the_apps_time() {
    let ms = Duration::from_millis;
    let w = World::with(Opts {
        proxy: ProxyConfig {
            first_byte: ms(1000),
            upload_idle: ms(1500),
            upload_total: ms(4000),
            ..ProxyConfig::default()
        },
        ..Opts::default()
    })
    .await
    .unwrap();
    let (url, seen) = noting_app().await;
    let host = public_sandbox(&w, &url).await;
    let all = usize::MAX;
    // Twice the app's time, sent without a long pause: the app gets it whole.
    let (status, body, took) = upload(&w, &host, "/sum", (8, 1), ms(250), all).await;
    assert_eq!((status.as_str(), body.as_str()), ("200", "8"));
    assert!(took >= ms(2000), "{took:?}");
    // A visitor that stops, and one that never comes to an end.
    let (status, _, took) = upload(&w, &host, "/sum", (8, 1), ms(100), 2).await;
    assert_eq!(status, "408");
    assert!((ms(1500)..ms(3500)).contains(&took), "{took:?}");
    let (status, _, took) = upload(&w, &host, "/sum", (1000, 1), ms(200), all).await;
    assert_eq!(status, "408");
    assert!((ms(4000)..ms(7000)).contains(&took), "{took:?}");
    // The app has its time after the body, and no more.
    let (status, _, took) = upload(&w, &host, "/never", (4, 1), ms(250), all).await;
    assert_eq!(status, "504");
    assert!((ms(2000)..ms(4000)).contains(&took), "{took:?}");
    // An app that takes nothing of a large body does not get the visitor's time.
    let (status, _, took) = upload(&w, &host, "/deaf", (8, 1 << 20), ms(0), all).await;
    assert_eq!(status, "504");
    assert!((ms(1000)..ms(3500)).contains(&took), "{took:?}");
    assert_eq!(seen.lock().unwrap().len(), 5);
}

// ---------------------------------------------------------------------------- reports

async fn set_reports(w: &World, app: &gateway::App, on: bool) {
    let ctx = w.owner_ctx(World::tenant_id(&app.tenant).unwrap()).unwrap();
    let input = SettingsInput {
        report_widget: Some(WidgetInput {
            enabled: Some(on),
            position: None,
        }),
        ..Default::default()
    };
    let node = World::node_id(&app.id).unwrap();
    let apps = &w.state.services.apps;
    apps.update_settings(&ctx, node, input, None).await.unwrap();
    // Not after the cache's 3 s.
    w.gw.core.invalidate_live_app(ctx.tenant, node);
}

fn state() -> String {
    format!("{}{}", uuid::Uuid::now_v7().simple(), "statestate")
}

async fn handoff(w: &World, host: &str, st: &str) -> Resp {
    let req = Req::get(host, &format!("/.ruum/v1/reports/handoff?state={st}"))
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-Dest", "document");
    send(w, req).await
}

/// Redeems the code of a handoff.
async fn redeem(w: &World, handoff: &Resp, st: &str) -> Resp {
    let to = url::Url::parse(handoff.header("location").unwrap()).unwrap();
    let code = to.query_pairs().find(|(k, _)| k == "code").unwrap().1;
    let req = Req::post(PLATFORM_HOST, "/.ruum-report/v1/session")
        .header("Cookie", &format!("__Host-ruum_report_state={st}"))
        .json(&json!({ "code": code, "state": st }));
    send(w, req).await
}

/// The server's own switch is off in this world: it hides the button only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_app_with_reports_off_takes_no_report() {
    let w = World::new().await.unwrap();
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
    let host = format!("garden.acme.{APPS_DOMAIN}");

    // On: a session, which names the app's address (backlog T-243), and a report.
    let session = async |w: &World| {
        let st = state();
        let r = redeem(w, &handoff(w, &host, &st).await, &st).await;
        assert_eq!(r.status, 201, "{}", r.text());
        let body = r.json().unwrap();
        assert_eq!(body["app_host"], host.as_str());
        let cookie = cookie_value(&r, "__Host-ruum_report").unwrap();
        (cookie, body["csrf_token"].as_str().unwrap().to_string())
    };
    let ask = |method: &str, path: &str, (cookie, csrf): &(String, String)| {
        Req::new(method, PLATFORM_HOST, path)
            .header("Cookie", &format!("__Host-ruum_report={cookie}"))
            .header("Ruum-Report-Csrf", csrf)
            .header("Content-Type", "multipart/form-data; boundary=b")
            .body(
                "--b\r\nContent-Disposition: form-data; name=\"description\"\r\n\r\nx\r\n--b--\r\n",
            )
    };
    let first = session(&w).await;
    let r = send(&w, ask("POST", "/.ruum-report/v1/reports", &first)).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let open = session(&w).await;
    let st = state();
    let pending = handoff(&w, &host, &st).await;
    assert_eq!(pending.status, 302);

    // Off: no handoff, no session for a code from before, and nothing for a session from before.
    set_reports(&w, &a, false).await;
    assert_eq!(handoff(&w, &host, &state()).await.status, 404);
    assert_eq!(redeem(&w, &pending, &st).await.status, 400);
    let r = send(&w, ask("GET", "/.ruum-report/v1/preview", &open)).await;
    assert_eq!(r.status, 401, "{}", r.text());
    let r = send(&w, ask("POST", "/.ruum-report/v1/reports", &open)).await;
    assert_eq!(r.status, 401, "{}", r.text());
    assert_eq!(w.app_reports(&a).await.unwrap().len(), 1);

    // On again.
    set_reports(&w, &a, true).await;
    session(&w).await;
}

/// Backlog S-52: every sign-in that starts gets through the platform, with and without a session
/// there; an address that is too long to keep gets a page that says so and signs in without it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_return_address_never_breaks_a_sign_in() {
    let w = World::new().await.unwrap();
    let (_, _, u, host) = app_scene(&w).await;
    let secret = w
        .platform_session(World::user_id(&u).unwrap())
        .await
        .unwrap();
    let start = async |return_to: &str| {
        let q: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("return_to", return_to)
            .finish();
        let req = Req::get(&host, &format!("/.ruum/v1/auth/start?{q}"))
            .header("Accept-Language", "et-EE,et;q=0.9");
        send(&w, req).await
    };
    for bad in [
        "//evil.example/x",
        "https://evil.example/",
        "/\\evil.example",
    ] {
        assert_eq!(start(bad).await.status, 400, "{bad}");
    }
    // What the gateway sends in place of an address that is too long (backlog T-562).
    let req = Req::get(&host, "/.ruum/v1/auth/start?too_long=1").header("Accept-Language", "et");
    let r = send(&w, req).await;
    assert_eq!(r.status, 400);
    assert!(r.text().contains("See link on liiga pikk"), "{}", r.text());
    assert!(r.set_cookies().is_empty());
    let (mut kept, mut told) = (0, 0);
    // Across the limit in small steps, and quotes, which JSON makes twice as long.
    let paths = (100..2048)
        .step_by(150)
        .map(|n| format!("/{}", "a".repeat(n)))
        .chain(
            (100..1000)
                .step_by(150)
                .map(|n| format!("/{}", "\"".repeat(n))),
        );
    for path in paths {
        let r = start(&path).await;
        if r.status == 400 {
            told += 1;
            let page = r.text();
            assert!(page.contains("<html lang=\"et\">"), "{page}");
            assert!(page.contains("See link on liiga pikk"), "{page}");
            assert!(
                page.contains("href=\"/.ruum/v1/auth/start?return_to=%2F\""),
                "{page}"
            );
            assert!(r.set_cookies().is_empty());
            continue;
        }
        kept += 1;
        assert_eq!(r.status, 302);
        let to = r.header("location").unwrap();
        let platform = w.http.get(to).send().await.unwrap();
        assert_eq!(
            platform.status().as_u16(),
            302,
            "no session, {}",
            path.len()
        );
        let platform = w
            .http
            .get(to)
            .header("Cookie", format!("ruum_session={secret}"))
            .send()
            .await
            .unwrap();
        assert_eq!(platform.status().as_u16(), 200, "{}", path.len());
    }
    assert!(kept >= 6 && told >= 6, "{kept} kept, {told} told");
}

/// Backlog A-32: the back button or an old link ends on a page that starts the sign-in again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_app_callback_offers_a_new_sign_in() {
    let w = World::new().await.unwrap();
    let (_, _, _, host) = app_scene(&w).await;
    for (accept, text) in [("en", "Sign in again</a>"), ("et", "Logi uuesti sisse</a>")] {
        let req = Req::get(&host, "/.ruum/v1/auth/callback").header("Accept-Language", accept);
        let r = send(&w, req).await;
        assert_eq!(r.status, 400);
        let page = r.text();
        assert!(page.contains(text), "{page}");
        assert!(
            page.contains("href=\"/.ruum/v1/auth/start?return_to=%2F\""),
            "{page}"
        );
        assert!(!page.contains("<script"), "{page}");
    }
}

/// Backlog A-32: an app sign-in has 20 minutes, in its state and in its nonce cookie.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_app_sign_in_has_twenty_minutes() {
    use base64::Engine as _;
    let w = World::new().await.unwrap();
    let (_, _, _, host) = app_scene(&w).await;
    let start = w
        .gateway_get(&host, "/.ruum/v1/auth/start?return_to=/", None)
        .await
        .unwrap();
    let cookies = start.set_cookies().join("\n");
    assert!(cookies.contains("__Host-ruum_auth="), "{cookies}");
    assert!(cookies.ends_with("; Max-Age=1200"), "{cookies}");
    let login = url::Url::parse(start.header("location").unwrap()).unwrap();
    let (_, state) = login.query_pairs().find(|(k, _)| k == "app_state").unwrap();
    let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(state.split('.').nth(1).unwrap())
        .unwrap();
    let claims: serde_json::Value = serde_json::from_slice(&claims).unwrap();
    let time = |name: &str| claims[name].as_i64().unwrap();
    assert_eq!(time("exp") - time("iat"), 1200);
}

/// Two tabs share the one nonce cookie, and any site can open the callback. Neither the older
/// tab nor a callback without a sign-in ends the sign-in that started last.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_callback_leaves_another_sign_in_alone() {
    let w = World::new().await.unwrap();
    let (_, _, u, host) = app_scene(&w).await;
    let (old, _) = code_for(&w, &u, &host).await;
    let (new, nonce) = code_for(&w, &u, &host).await;
    let nonce = format!("__Host-ruum_auth={nonce}");
    let callback = "/.ruum/v1/auth/callback";
    let code = post_code(&w, &host, &new).await;
    let cookies = format!("{code}; {nonce}");
    for (target, cookies) in [
        (old.as_str(), &cookies),
        ("/.ruum/v1/auth/callback?code=x&state=y", &cookies),
        (callback, &nonce),
    ] {
        let r = w.gateway_get(&host, target, Some(cookies)).await.unwrap();
        assert_eq!(r.status, 400, "{target}");
        assert!(!has_session(&r));
        assert_eq!(cookie_value(&r, "__Host-ruum_auth"), None, "{target}");
        if target != callback {
            assert_eq!(cookie_value(&r, "__Host-ruum_code"), None, "{target}");
        }
    }
    let r = w
        .gateway_get(&host, callback, Some(&cookies))
        .await
        .unwrap();
    assert_eq!(r.status, 302, "{}", r.text());
    assert!(has_session(&r));
    // The nonce ends with its own sign-in, also when the code was used already.
    assert_eq!(cookie_value(&r, "__Host-ruum_auth").as_deref(), Some(""));
    let again = w
        .gateway_get(&host, callback, Some(&cookies))
        .await
        .unwrap();
    assert_eq!(again.status, 400);
    assert_eq!(
        cookie_value(&again, "__Host-ruum_code").as_deref(),
        Some("")
    );
    assert_eq!(
        cookie_value(&again, "__Host-ruum_auth").as_deref(),
        Some("")
    );
}
