//! Card CONSENT-1: no cookie without a use. The real `ruum-gateway` listener -> the real
//! `ruum-api` internal listener -> `ruum-core` on the in-memory services. A page, an app with a
//! server, the browser script, the telemetry and the press of "Report a problem" set no cookie, and
//! the report has the records of the page of its window only. The same in a real
//! browser: `web/e2e/noCookie.e2e.ts`.

mod support;

use support::*;

use ruum_core::apps::settings::{SettingsInput, TelemetryMode};
use ruum_gateway::session::random_value;
use ruum_testkit::gateway::token::{Expect, verify_user_token};
use ruum_testkit::gateway::{self, Access, App, Env, GatewayWorld, Req, Resp};
use serde_json::{Value, json};
use std::time::Duration;

const PLATFORM: &str = "ruum.localhost";
const AT: &str = "2026-01-01T00:00:00Z";

async fn send(w: &World, req: Req) -> Resp {
    gateway::http::send(w.gateway, &req, Duration::from_secs(20))
        .await
        .expect("gateway response")
}

/// A public app: static files, or (`server`) a proxied app that echoes what it gets.
async fn public_app(w: &World, slug: &str, server: bool) -> (App, String, Option<gateway::Echo>) {
    let t = w.seed_tenant(&format!("{slug}space")).await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, slug, Access::Public).await.unwrap();
    let files = gateway::files(&[("index.html", b"hi")]);
    let d = w
        .seed_deployment(&a, Env::Live, &files, None)
        .await
        .unwrap();
    w.set_live(&a, &d).await.unwrap();
    let echo = if server {
        let echo = gateway::Echo::start().await;
        w.set_upstream(&d, &echo.url).await.unwrap();
        Some(echo)
    } else {
        None
    };
    (a, format!("{slug}.{slug}space.{APPS_DOMAIN}"), echo)
}

fn press(host: &str, page: &str, traces: &str) -> Req {
    Req::post(host, "/.ruum/v1/reports/open")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-Dest", "document")
        .body(format!("page={page}&traces={}", traces.replace(' ', "+")))
}

/// The handoff with `named` (what [`press_report`] gives, or nothing) from the client address
/// `from`, the report session, and the preview of the report.
async fn preview(w: &World, host: &str, named: &str, from: &str) -> Value {
    let st = "s".repeat(40);
    let req = Req::get(
        host,
        &format!("/.ruum/v1/reports/handoff?state={st}{named}"),
    )
    .header("Sec-Fetch-Mode", "navigate")
    .header("Sec-Fetch-Dest", "document")
    .header("X-Forwarded-For", from);
    let h = send(w, req).await;
    assert_eq!(h.status, 302, "{}", h.text());
    assert!(h.set_cookies().is_empty(), "the handoff sets no cookie");
    let location = url::Url::parse(h.header("location").unwrap()).unwrap();
    let code = location.query_pairs().find(|(k, _)| k == "code").unwrap().1;
    let r = send(
        w,
        Req::post(PLATFORM, "/.ruum-report/v1/session")
            .header("Cookie", &format!("__Host-ruum_report_state={st}"))
            .json(&json!({ "code": code, "state": st })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.text());
    let session = cookie_value(&r, "__Host-ruum_report").unwrap();
    let p = send(
        w,
        Req::get(PLATFORM, "/.ruum-report/v1/preview")
            .header("Cookie", &format!("__Host-ruum_report={session}"))
            .header(
                "Ruum-Report-Csrf",
                r.json().unwrap()["csrf_token"].as_str().unwrap(),
            ),
    )
    .await;
    assert_eq!(p.status, 200, "{}", p.text());
    p.json().unwrap()
}

/// How many records a preview has, those without personal fields too.
fn records(p: &Value) -> u64 {
    p["records_without_personal_fields"].as_u64().unwrap()
        + p["records"].as_array().unwrap().len() as u64
}

fn error(name: &str) -> Value {
    json!({ "kind": "error", "at": AT, "template": "Cannot save {order}", "fields": { "order": name } })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_a_server_app_the_script_and_telemetry_set_no_cookie() {
    let w = World::new().await.unwrap();
    for server in [false, true] {
        let slug = if server { "shop" } else { "garden" };
        let (_, host, _echo) = public_app(&w, slug, server).await;
        for req in [
            Req::get(&host, "/"),
            Req::get(&host, "/missing"),
            Req::get(&host, "/.ruum/v1/script.js"),
            Req::post(&host, "/.ruum/v1/telemetry")
                .json(&json!({ "page": random_value(), "events": [error("a")] })),
        ] {
            let label = req.label();
            let r = send(&w, req).await;
            assert!(r.set_cookies().is_empty(), "{host} {label} set a cookie");
        }
        // The cookie of the release before is not read, and goes.
        let old = format!("__Host-ruum_visit={}", random_value());
        let r = send(&w, Req::get(&host, "/").header("Cookie", &old)).await;
        let set = r.set_cookies();
        assert_eq!(set.len(), 1);
        assert!(set[0].starts_with("__Host-ruum_visit=;") && set[0].contains("Max-Age=0"));
    }
}

/// What an app with a server gets for a visitor without an account: `anonymous`, no role, and an
/// ID that is new for each request. It gets no cookie with a `ruum` name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_app_gets_a_new_anonymous_id_for_each_request() {
    let w = World::new().await.unwrap();
    let (a, host, _echo) = public_app(&w, "shop", true).await;
    let cookie = &format!("__Host-ruum_page={}", random_value());
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..3 {
        let r = send(&w, Req::get(&host, "/").header("Cookie", cookie)).await;
        let v = gateway::echoed("GET /", &r).unwrap();
        assert!(
            gateway::echoed_header(&v, "cookie").is_empty(),
            "the app got a cookie of the gateway"
        );
        let token = gateway::echoed_header(&v, "ruum-user").remove(0);
        let claims = verify_user_token(&token, &w.gw.tokens.jwks(), &Expect::live(ISSUER, &a.id))
            .expect("the token holds");
        assert_eq!(claims["actor"], "anonymous");
        let sub = claims["sub"].as_str().unwrap().to_string();
        assert!(sub.starts_with("anonymous:") && sub.len() == 32, "{sub}");
        seen.insert(sub);
    }
    assert_eq!(seen.len(), 3, "an ID came again: {seen:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_report_has_the_records_of_the_page_whose_button_was_pressed() {
    let w = World::new().await.unwrap();
    let (_, host, _) = public_app(&w, "garden", false).await;
    let (mine, other) = (random_value(), random_value());
    for (page, names) in [(&mine, vec!["m1", "m2"]), (&other, vec!["o1"])] {
        let events: Vec<Value> = names.into_iter().map(error).collect();
        let r = send(
            &w,
            Req::post(&host, "/.ruum/v1/telemetry")
                .json(&json!({ "page": page, "events": events })),
        )
        .await;
        assert_eq!(r.status, 202);
    }
    let r = send(&w, press(&host, &mine, "")).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let body = r.text();
    assert!(
        body.contains(&format!(
            "url=https://{PLATFORM}/report?app_origin=https%3A%2F%2F{host}#page="
        )),
        "{body}"
    );
    assert!(
        !body.contains(&mine),
        "the code is in no page and no address"
    );
    // Kimi's independent review of CONSENT-1, finding 2: a script of the app can send this form
    // without a press, so the answer keeps nothing in the browser.
    assert!(r.set_cookies().is_empty());
    let from = "203.0.113.7";
    // Finding 3: two windows open at once, and each has the page of its own button.
    let first = press_report(w.gateway, &host, "", from, &mine, "").await;
    let second = press_report(w.gateway, &host, "", from, &other, "").await;
    assert_eq!(records(&preview(&w, &host, &first, from).await), 2);
    assert_eq!(records(&preview(&w, &host, &second, from).await), 1);
    let (one, two) = ("2001:db8:1:1::1", "2001:db8:1:1::2");
    let v6 = press_report(w.gateway, &host, "", one, &mine, "").await;
    assert_eq!(records(&preview(&w, &host, &v6, one).await), 2);
    assert_eq!(records(&preview(&w, &host, &v6, two).await), 0, "one /64");
    // Without the press there is no page, so there are no records.
    assert_eq!(records(&preview(&w, &host, "", from).await), 0);
    // Nor with a changed or a doubled reference, or with a link that somebody else sent.
    let changed = format!("{}{}", &first[..first.len() - 8], "AAAAAAAA");
    for (named, at) in [
        (changed.as_str(), from),
        (&format!("{first}{second}"), from),
        (&format!("&page={mine}"), from),
        (&first, "198.51.100.4"),
    ] {
        assert_eq!(records(&preview(&w, &host, named, at).await), 0, "{named}");
    }
}

/// Another site, a script, a frame and an app without reports choose no page for a report.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_form_of_the_app_that_opens_a_window_names_a_page() {
    let w = World::new().await.unwrap();
    let (a, host, _) = public_app(&w, "garden", false).await;
    let page = random_value();
    let form = |site: &str, mode: &str, dest: &str, body: String| {
        Req::post(&host, "/.ruum/v1/reports/open")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Sec-Fetch-Site", site)
            .header("Sec-Fetch-Mode", mode)
            .header("Sec-Fetch-Dest", dest)
            .body(body)
    };
    let good = format!("page={page}");
    for (req, status) in [
        (
            form("cross-site", "navigate", "document", good.clone()),
            400,
        ),
        (form("same-site", "navigate", "document", good.clone()), 400),
        (form("none", "navigate", "document", good.clone()), 400),
        (form("same-origin", "cors", "document", good.clone()), 400),
        (form("same-origin", "navigate", "iframe", good.clone()), 400),
        (
            form("same-origin", "navigate", "document", "page=x".into()),
            400,
        ),
        (
            form("same-origin", "navigate", "document", String::new()),
            400,
        ),
        (
            form("same-origin", "navigate", "document", "x".repeat(9000)),
            413,
        ),
        (Req::get(&host, "/.ruum/v1/reports/open"), 404),
        (
            Req::post(&host, "/.ruum/v1/reports/open").body(good.clone()),
            400,
        ),
    ] {
        let r = send(&w, req).await;
        assert_eq!(r.status, status, "{}", r.text());
        assert!(r.set_cookies().is_empty());
    }
    let off = SettingsInput {
        report_widget: Some(ruum_core::apps::settings::WidgetInput {
            enabled: Some(false),
            position: None,
        }),
        ..Default::default()
    };
    let ctx = w.owner_ctx(World::tenant_id(&a.tenant).unwrap()).unwrap();
    let apps = &w.state.services.apps;
    apps.update_settings(&ctx, World::node_id(&a.id).unwrap(), off, None)
        .await
        .unwrap();
    // The gateway keeps settings for at most 3 s.
    tokio::time::sleep(Duration::from_millis(3200)).await;
    let r = send(&w, press(&host, &page, "")).await;
    assert_eq!(r.status, 404);
    assert!(r.set_cookies().is_empty());
}

/// The app's server records join a page only by the proof of their trace: with a batch or with
/// the press. A trace that the page only names, or the proof of another app, does nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_keeps_the_traces_it_proves() {
    let w = World::new().await.unwrap();
    let (_, host, _echo) = public_app(&w, "shop", true).await;
    let (_, other_host, _echo2) = public_app(&w, "store", true).await;
    let mut proofs = Vec::new();
    for h in [&host, &host, &other_host] {
        let r = send(&w, Req::get(h, "/").header("Sec-Fetch-Site", "same-origin")).await;
        proofs.push(trace_proof(&r).expect("the answer has the proof of its trace"));
    }
    let trace = |i: usize| proofs[i][..32].to_string();
    let page = random_value();
    let kept = || {
        let all = w.gw.visits.traces(&page).into_iter();
        all.map(|t| t.trace_id).collect::<Vec<_>>()
    };
    let forged = format!("{}{}", "0".repeat(31), &proofs[0][31..]);
    let r = send(
        &w,
        Req::post(&host, "/.ruum/v1/telemetry").json(&json!({
            "page": page,
            "traces": [proofs[0], proofs[0], proofs[2], forged, trace(1), "x"],
            "events": [
                { "kind": "error", "at": AT, "message": "a", "trace_id": trace(0) },
                { "kind": "error", "at": AT, "message": "b", "trace_id": trace(1) }
            ]
        })),
    )
    .await;
    assert_eq!(r.status, 202);
    assert_eq!(kept(), vec![trace(0)]);
    let r = send(&w, press(&host, &page, &proofs[1..].join(" "))).await;
    assert_eq!(r.status, 200);
    assert_eq!(kept(), vec![trace(0), trace(1)]);

    // Another page that got the same proofs (from a cache, say) keeps nothing with them.
    let other = random_value();
    let r = send(&w, press(&host, &other, &proofs.join(" "))).await;
    assert_eq!(r.status, 200);
    assert!(w.gw.visits.traces(&other).is_empty());
    // A page of another origin that asks for the same address gets no proof.
    let r = send(
        &w,
        Req::get(&host, "/")
            .header("Sec-Fetch-Site", "cross-site")
            .header("Sec-Fetch-Mode", "no-cors"),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(trace_proof(&r), None);
}

/// One question for the whole app: the gateway tells the script to ask in a live app only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_app_in_full_mode_asks_and_records_nothing_more_without_a_yes() {
    let w = World::new().await.unwrap();
    let (a, host, _) = public_app(&w, "garden", false).await;
    let ctx = w.owner_ctx(World::tenant_id(&a.tenant).unwrap()).unwrap();
    let full = SettingsInput {
        telemetry_mode: Some(TelemetryMode::Full),
        ..Default::default()
    };
    let apps = &w.state.services.apps;
    apps.update_settings(&ctx, World::node_id(&a.id).unwrap(), full, None)
        .await
        .unwrap();
    let script = send(&w, Req::get(&host, "/.ruum/v1/script.js")).await;
    assert!(script.text().contains("\"mode\":\"full\""));
    assert!(script.text().contains("\"ask\":true"));
    let click = json!({ "kind": "breadcrumb", "at": AT, "message": "click button Save" });
    for (agreed, stored) in [(None, 1), (Some(false), 2), (Some(true), 4)] {
        let mut batch = json!({ "events": [click, error("e")] });
        if let Some(yes) = agreed {
            batch["agreed"] = json!(yes);
        }
        let r = send(&w, Req::post(&host, "/.ruum/v1/telemetry").json(&batch)).await;
        assert_eq!(r.status, 202);
        assert_eq!(
            w.telemetry_logs(&a).await.unwrap().len(),
            stored,
            "{agreed:?}"
        );
    }
}

/// An app with a server in a real browser: the page, a call of its own and the browser script's
/// batches leave nothing in Chromium (`web/e2e/support/serverApp.ts`). The browser suite cannot
/// start a sandbox, so this test stands a small server behind the real gateway. It needs Node.js
/// 22 and `npm ci` in `web`; the job of the browser suite runs it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs Node.js and Playwright's Chromium: npm ci in web, then --ignored"]
async fn a_server_app_leaves_nothing_in_a_real_browser() {
    let w = World::new().await.unwrap();
    let (a, host, _) = public_app(&w, "shop", false).await;
    let app = axum::Router::new()
        .route(
            "/",
            axum::routing::get(|| async {
                axum::response::Html(
                    "<!doctype html><title>Shop</title><script src=\"/.ruum/v1/script.js\"></script>\
                     <h1>Shop</h1><button onclick=\"fetch('/api').then(() => {\
                     throw new Error('shop') })\">Fail</button>",
                )
            }),
        )
        .route("/api", axum::routing::get(|| async { "{}" }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let d = w
        .seed_deployment(
            &a,
            Env::Live,
            &gateway::files(&[("index.html", b"x")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&a, &d).await.unwrap();
    w.set_upstream(&d, &url).await.unwrap();
    let web = concat!(env!("CARGO_MANIFEST_DIR"), "/../../web");
    let port = w.gateway.port().to_string();
    let out = tokio::process::Command::new("node")
        .args(["e2e/support/serverApp.ts", &port, APPS_DOMAIN, &host])
        .current_dir(web)
        .output()
        .await
        .expect("node starts");
    let text = String::from_utf8_lossy(&out.stdout);
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{text}{errors}");
    // The error of the page is stored, with the trace of the request that made the page.
    let logs = w.telemetry_logs(&a).await.unwrap();
    assert_eq!(logs.len(), 1, "{logs:?}");
    assert!(logs[0]["user"].as_str().unwrap().starts_with("anonymous:"));
    let stored = String::from_utf8(w.telemetry_store.dump()).unwrap();
    assert!(
        stored.contains(ruum_core::telemetry::LOG_TRACE_ID),
        "{stored}"
    );
}
