//! End-to-end tests of card G-4 (the report origin): the real `ruum-gateway` listener -> the
//! real `ruum-api` internal listener -> `ruum-core` (issues, telemetry raw copies) on the
//! in-memory services. The T-6 cases of the report origin run in `t6_world.rs`; these tests add
//! what a case cannot see: the raw copy of a signed-in batch (backlog T-168), the preview's own
//! values, `include` into the issue, the CSRF header, other origins and the limits.

mod support;

use support::*;

use ruum_core::apps::settings::SettingsInput;
use ruum_gateway::reports::{MemoryReportStore, PgReportStore, ReportLimits, ReportStore};
use ruum_gateway::session::page_visit;
use ruum_testkit::gateway::{self, Access, Env, GatewayWorld, Req};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

const PLATFORM: &str = "ruum.localhost";

async fn send(w: &World, req: Req) -> gateway::Resp {
    gateway::http::send(w.gateway, &req, Duration::from_secs(20))
        .await
        .expect("gateway response")
}

/// Signs `u` in on `host`: the cookie header (the session), the visit and the page's code.
async fn signed_in(w: &World, u: &gateway::User, host: &str) -> (String, String, String) {
    let (target, nonce) = code_for(w, u, host).await;
    let cb = w
        .gateway_get(host, &target, Some(&format!("__Host-ruum_auth={nonce}")))
        .await
        .unwrap();
    assert_eq!(cb.status, 302);
    let session = cookie_value(&cb, "__Host-ruum_app").expect("app session cookie");
    let page = ruum_gateway::session::random_value();
    (
        format!("__Host-ruum_app={session}"),
        page_visit(&page, Some(&session)),
        page,
    )
}

fn state() -> String {
    format!("{}{}", uuid::Uuid::now_v7().simple(), "statestate")
}

/// The press on `page` (none when empty), the handoff (a top-level navigation) and
/// `createReportSession`: the report cookie header and the CSRF token.
async fn report_session(w: &World, host: &str, cookies: &str, page: &str) -> (String, String) {
    let st = state();
    let named = match page {
        "" => String::new(),
        page => press_report(w.gateway, host, cookies, "", page, "").await,
    };
    let mut req = Req::get(
        host,
        &format!("/.ruum/v1/reports/handoff?state={st}{named}"),
    )
    .header("Sec-Fetch-Mode", "navigate")
    .header("Sec-Fetch-Dest", "document");
    if !cookies.is_empty() {
        req = req.header("Cookie", cookies);
    }
    let h = send(w, req).await;
    assert_eq!(h.status, 302, "{}", h.text());
    let location = url::Url::parse(h.header("location").unwrap()).unwrap();
    assert_eq!(location.host_str(), Some(PLATFORM));
    assert_eq!(location.path(), "/report/callback");
    let code = location
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();
    assert!(h.set_cookies().is_empty(), "the handoff sets no cookie");
    let r = send(
        w,
        Req::post(PLATFORM, "/.ruum-report/v1/session")
            .header("Cookie", &format!("__Host-ruum_report_state={st}"))
            .json(&json!({ "code": code, "state": st })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.text());
    let cookie = cookie_value(&r, "__Host-ruum_report").unwrap();
    let csrf = r.json().unwrap()["csrf_token"]
        .as_str()
        .unwrap()
        .to_string();
    (format!("__Host-ruum_report={cookie}"), csrf)
}

fn form(parts: &[(&str, &str)]) -> (String, String) {
    let mut body = String::new();
    for (name, value) in parts {
        body.push_str(&format!(
            "--g4b\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        ));
    }
    body.push_str("--g4b--\r\n");
    ("multipart/form-data; boundary=g4b".into(), body)
}

async fn file(w: &World, cookie: &str, csrf: &str, parts: &[(&str, &str)]) -> gateway::Resp {
    let (ct, body) = form(parts);
    send(
        w,
        Req::post(PLATFORM, "/.ruum-report/v1/reports")
            .header("Cookie", cookie)
            .header("Ruum-Report-Csrf", csrf)
            .header("Content-Type", &ct)
            .body(body),
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_in_reporter_sees_and_includes_own_values() {
    let w = World::new().await.unwrap();
    let (t, a, u, host) = app_scene(&w).await;
    let tid = World::tenant_id(&t).unwrap();
    let aid = World::node_id(&a.id).unwrap();
    let ctx = w.owner_ctx(tid).unwrap();
    w.state
        .services
        .apps
        .update_settings(
            &ctx,
            aid,
            SettingsInput {
                raw_copy_days: Some(7),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let (cookies, visit, page) = signed_in(&w, &u, &host).await;
    let r = send(
        &w,
        Req::post(&host, "/.ruum/v1/telemetry")
            .header("Cookie", &cookies)
            .json(
                &json!({ "page": page, "events": [{ "kind": "error", "at": "2026-01-01T00:00:00Z",
                "template": "Cannot save {order}", "fields": { "order": "g4-order-42" } }] }),
            ),
    )
    .await;
    assert_eq!(r.status, 202);
    // T-168: the signed-in batch kept a raw copy, and its locator is in the visit map.
    assert_eq!(w.gw.visits.records(&visit).len(), 1);

    let (report, csrf) = report_session(&w, &host, &cookies, &page).await;
    // The preview needs the CSRF header, and no other origin may use it.
    let get = |c: Option<&str>| {
        let mut req = Req::get(PLATFORM, "/.ruum-report/v1/preview").header("Cookie", &report);
        if let Some(c) = c {
            req = req.header("Ruum-Report-Csrf", c);
        }
        req
    };
    assert_eq!(send(&w, get(None)).await.status, 403);
    assert_eq!(send(&w, get(Some("guess"))).await.status, 403);
    let other_origin = send(
        &w,
        get(Some(&csrf)).header("Origin", &format!("https://{host}")),
    )
    .await;
    assert_eq!(other_origin.status, 403);
    let p = send(&w, get(Some(&csrf))).await;
    assert_eq!(p.status, 200, "{}", p.text());
    assert!(p.header("access-control-allow-origin").is_none());
    assert_eq!(p.header("cache-control"), Some("no-store"));
    let preview = p.json().unwrap();
    assert_eq!(preview["raw_copy"], true);
    assert_eq!(
        preview["records"][0]["personal_fields"],
        json!([{ "field": "order", "value": "g4-order-42" }])
    );
    // The page sends the IDs of the records that it showed (review T-5, PV-4).
    let seen = json!([preview["records"][0]["id"]]).to_string();

    let filed = file(
        &w,
        &report,
        &csrf,
        &[
            ("description", "Saving an order fails"),
            ("choices", "{\"order\":\"include\"}"),
            ("records", &seen),
            (
                "context",
                "{\"route\":\"/orders?id=9\",\"browser\":\"Firefox\"}",
            ),
            ("error_reference", "7K3QX9M2AB"),
            ("email", "reporter@example.test"),
        ],
    )
    .await;
    assert_eq!(filed.status, 201, "{}", filed.text());
    let body = filed.json().unwrap();
    // Review of G-4, finding 4: Mari is a guest with a share of the app only. She cannot see
    // the app's issues, so she gets no issue id and a receipt token to follow her report.
    assert!(
        body.get("issue_id").is_none(),
        "a guest who cannot see the issue gets no issue id: {body}"
    );
    assert!(
        body["receipt_token"]
            .as_str()
            .is_some_and(|t| t.starts_with("ruum_rcpt_")),
        "a guest who cannot see the issue gets a receipt token: {body}"
    );
    let reports = w.app_reports(&a).await.unwrap();
    assert_eq!(reports.len(), 1);
    let rep = &reports[0];
    assert_eq!(rep["reporter_member"], false);
    assert_eq!(rep["raw_records"], 1);
    assert_eq!(rep["records"], 1);
    assert_eq!(rep["choices"], json!({ "order": "include" }));
    assert!(rep["revealed"].to_string().contains("g4-order-42"));
    assert_eq!(rep["error_reference"], "7K3QX9M2AB");
    assert_eq!(
        rep["context"],
        json!({ "route": "/orders", "browser": "Firefox" })
    );
    // The session ended with the report.
    let again = send(&w, get(Some(&csrf))).await;
    assert_eq!(again.status, 401);
}

/// Review T-5, PV-4: the page sends the IDs of the records that the reporter saw; a record that
/// arrives after the preview is not attached and its value is not revealed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_report_attaches_only_the_records_of_the_preview() {
    let w = World::new().await.unwrap();
    let (t, a, u, host) = app_scene(&w).await;
    let tid = World::tenant_id(&t).unwrap();
    w.state
        .services
        .apps
        .update_settings(
            &w.owner_ctx(tid).unwrap(),
            World::node_id(&a.id).unwrap(),
            SettingsInput {
                raw_copy_days: Some(7),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let (cookies, visit, page) = signed_in(&w, &u, &host).await;
    let browse = |order: &str| {
        Req::post(&host, "/.ruum/v1/telemetry")
            .header("Cookie", &cookies)
            .json(
                &json!({ "page": page, "events": [{ "kind": "error", "at": "2026-01-01T00:00:00Z",
                "template": "Cannot save {order}", "fields": { "order": order } }] }),
            )
    };
    assert_eq!(send(&w, browse("seen-42")).await.status, 202);
    let (report, csrf) = report_session(&w, &host, &cookies, &page).await;
    let p = send(
        &w,
        Req::get(PLATFORM, "/.ruum-report/v1/preview")
            .header("Cookie", &report)
            .header("Ruum-Report-Csrf", &csrf),
    )
    .await;
    let id = p.json().unwrap()["records"][0]["id"].clone();
    assert_eq!(send(&w, browse("unseen-43")).await.status, 202);
    assert_eq!(w.gw.visits.records(&visit).len(), 2, "the page has both");
    let filed = file(
        &w,
        &report,
        &csrf,
        &[
            ("description", "Saving an order fails"),
            ("choices", "{\"order\":\"include\"}"),
            ("records", &json!([id]).to_string()),
        ],
    )
    .await;
    assert_eq!(filed.status, 201, "{}", filed.text());
    let reports = w.app_reports(&a).await.unwrap();
    assert_eq!(reports[0]["records"], 1);
    let revealed = reports[0]["revealed"].to_string();
    assert!(
        revealed.contains("seen-42") && !revealed.contains("unseen-43"),
        "{revealed}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn public_apps_limit_reports_per_visitor_and_per_app() {
    let w = World::with(Opts {
        report_limits: Some(ReportLimits {
            reports_per_visitor: 1,
            reports_per_app: 2,
            ..ReportLimits::default()
        }),
        ..Opts::default()
    })
    .await
    .unwrap();
    let t = w.seed_tenant("plaza").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, "board", Access::Public).await.unwrap();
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
    let host = format!("board.plaza.{APPS_DOMAIN}");
    // One visitor: the second report of the visit is refused.
    let visit = fresh_visit();
    let (report, csrf) = report_session(&w, &host, "", &visit).await;
    let r = file(&w, &report, &csrf, &[("description", "first")]).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let token = r.json().unwrap()["receipt_token"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(token.starts_with("ruum_rcpt_"));
    let (report, csrf) = report_session(&w, &host, "", &visit).await;
    let r = file(&w, &report, &csrf, &[("description", "second")]).await;
    assert_eq!(r.status, 429);
    assert!(r.header("retry-after").is_some());
    // Another visitor files one more; the app's bucket is then full for every new visitor.
    let (report, csrf) = report_session(&w, &host, "", "").await;
    assert_eq!(
        file(&w, &report, &csrf, &[("description", "third")])
            .await
            .status,
        201
    );
    let (report, csrf) = report_session(&w, &host, "", "").await;
    assert_eq!(
        file(&w, &report, &csrf, &[("description", "fourth")])
            .await
            .status,
        429
    );
    assert_eq!(w.app_reports(&a).await.unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_reports_are_refused_without_filing() {
    let w = World::new().await.unwrap();
    let t = w.seed_tenant("plaza").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, "board", Access::Public).await.unwrap();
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
    let host = format!("board.plaza.{APPS_DOMAIN}");
    let (report, csrf) = report_session(&w, &host, "", "").await;
    for parts in [
        vec![("choices", "{}")],
        vec![("description", "x"), ("choices", "[1]")],
        vec![("description", "x"), ("choices", "{\"a\":\"show\"}")],
        vec![("description", "x"), ("error_reference", "nope")],
        vec![("description", "x"), ("attach_logs", "maybe")],
        vec![("description", "x"), ("records", "all")],
        vec![("description", "x"), ("records", "{\"a\":1}")],
    ] {
        let r = file(&w, &report, &csrf, &parts).await;
        assert_eq!(r.status, 422, "{parts:?}: {}", r.text());
    }
    // A screenshot over 5 MiB.
    let big = "a".repeat(5 * 1024 * 1024 + 10);
    let r = file(
        &w,
        &report,
        &csrf,
        &[("description", "x"), ("screenshot", &big)],
    )
    .await;
    assert_eq!(r.status, 413);
    // Review of G-4, finding 3: a screenshot or a drawing is not stored yet, so it is refused,
    // never accepted and dropped. An empty part is no screenshot.
    for part in ["screenshot", "drawing"] {
        let r = file(
            &w,
            &report,
            &csrf,
            &[("description", "x"), (part, "PNG-or-shapes")],
        )
        .await;
        assert_eq!(r.status, 422, "{part}: {}", r.text());
        assert!(r.text().contains("not stored yet"), "{}", r.text());
    }
    // A description over 5000 characters is refused in the gateway.
    let long = "d".repeat(5001);
    let r = file(&w, &report, &csrf, &[("description", &long)]).await;
    assert_eq!(r.status, 422, "{}", r.text());
    // Not multipart.
    let r = send(
        &w,
        Req::post(PLATFORM, "/.ruum-report/v1/reports")
            .header("Cookie", &report)
            .header("Ruum-Report-Csrf", &csrf)
            .json(&json!({ "description": "x" })),
    )
    .await;
    assert_eq!(r.status, 422);
    assert!(w.app_reports(&a).await.unwrap().is_empty());
    // Unknown paths of the report origin, and the report paths on the app origin.
    assert_eq!(
        send(&w, Req::get(PLATFORM, "/.ruum-report/v1/other"))
            .await
            .status,
        404
    );
    assert_eq!(send(&w, Req::get(PLATFORM, "/")).await.status, 404);
    assert_eq!(
        send(&w, Req::get(&host, "/.ruum-report/v1/preview"))
            .await
            .status,
        404
    );
}

/// A public, approved, live app `slug` of a new tenant `tenant`: the app and its host.
async fn public_app(w: &World, tenant: &str, slug: &str) -> (gateway::App, String) {
    let t = w.seed_tenant(tenant).await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, slug, Access::Public).await.unwrap();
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
    let host = format!("{slug}.{}.{APPS_DOMAIN}", t.slug);
    (a, host)
}

/// A handoff without cookies (a new anonymous visit each time): its status.
async fn bare_handoff(w: &World, host: &str) -> u16 {
    let st = state();
    send(
        w,
        Req::get(host, &format!("/.ruum/v1/reports/handoff?state={st}"))
            .header("Sec-Fetch-Mode", "navigate")
            .header("Sec-Fetch-Dest", "document"),
    )
    .await
    .status
}

/// Review of G-4, finding 2 (and Kimi's draft 3): requests without cookies to the handoff of
/// one tenant's public app make no window entry each, take at most the tenant's share of the
/// codes, and never stop the reports of another tenant.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_tenants_visitors_never_stop_another_tenants_reports() {
    let w = World::with(Opts {
        report_limits: Some(ReportLimits {
            handoffs_per_app: 1000,
            handoffs_per_tenant: 1000,
            max_pending: 8,
            pending_per_tenant: 4,
            ..ReportLimits::default()
        }),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (_, flooded) = public_app(&w, "plaza", "board").await;
    let (b, other) = public_app(&w, "market", "stall").await;
    let mut refused = 0;
    for _ in 0..40 {
        match bare_handoff(&w, &flooded).await {
            302 => {}
            429 => refused += 1,
            s => panic!("a bare handoff answered {s}"),
        }
    }
    // The tenant's share of the codes (4, while they live) is all the flood gets.
    assert!(refused > 0, "the tenant's share of the codes did not hold");
    let sizes = w.gw.reports.sizes();
    // No window per request: the only visitor window is the client address's (card
    // REPORT-LIM, backlog T-233; IPv4 has no network window).
    assert_eq!(sizes.visitor_windows, 1, "a new visit made a window entry");
    assert!(sizes.codes <= 4, "{sizes:?}");
    // A visitor of another tenant still gets a code, a session and files a report.
    assert_eq!(bare_handoff(&w, &other).await, 302);
    let (report, csrf) = report_session(&w, &other, "", "").await;
    let r = file(&w, &report, &csrf, &[("description", "still works")]).await;
    assert_eq!(r.status, 201, "{}", r.text());
    assert_eq!(w.app_reports(&b).await.unwrap().len(), 1);
}

/// Review of G-4, finding 2: the app's bucket is checked before the visitor's, and a
/// handoff that the app's bucket refuses counts nowhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handoff_refused_by_the_app_counts_nowhere() {
    let w = World::with(Opts {
        report_limits: Some(ReportLimits {
            handoffs_per_app: 2,
            ..ReportLimits::default()
        }),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (_, host) = public_app(&w, "plaza", "board").await;
    assert_eq!(bare_handoff(&w, &host).await, 302);
    assert_eq!(bare_handoff(&w, &host).await, 302);
    for _ in 0..10 {
        assert_eq!(bare_handoff(&w, &host).await, 429);
    }
    let sizes = w.gw.reports.sizes();
    // The client address's window only (card REPORT-LIM): the refused handoffs made none.
    assert_eq!(sizes.visitor_windows, 1, "{sizes:?}");
    assert_eq!(sizes.codes, 2, "{sizes:?}");
}

/// Kimi's draft 1, confirmed by the second review: a signed-in person who is not in the
/// tenant may use a public app (the gateway's `public_open`), so the person may report on it
/// too. The report is filed with the person's pairwise subject, and the person gets a receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_in_outsider_reports_on_a_public_app() {
    let w = World::new().await.unwrap();
    let (a, host) = public_app(&w, "plaza", "board").await;
    let elsewhere = w.seed_tenant("globex").await.unwrap();
    let outsider = w.seed_user(&elsewhere, "ines").await.unwrap();
    let (cookies, visit, page) = signed_in(&w, &outsider, &host).await;
    let (report, csrf) = report_session(&w, &host, &cookies, &page).await;
    let p = send(
        &w,
        Req::get(PLATFORM, "/.ruum-report/v1/preview")
            .header("Cookie", &report)
            .header("Ruum-Report-Csrf", &csrf),
    )
    .await;
    assert_eq!(p.status, 200, "{}", p.text());
    let r = file(&w, &report, &csrf, &[("description", "The board is empty")]).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let body = r.json().unwrap();
    assert!(body.get("issue_id").is_none(), "{body}");
    assert!(body["receipt_token"].is_string(), "{body}");
    let reports = w.app_reports(&a).await.unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["reporter_member"], false);
    // Filed as the signed-in person (a pairwise subject), not as an anonymous visit.
    let reporter = reports[0]["reporter"].as_str().unwrap_or_default();
    assert_eq!(reporter.len(), 22, "{reporter}");
    let anonymous = ruum_gateway::session::anonymous_subject(&visit);
    assert_ne!(
        Some(reporter),
        anonymous.strip_prefix("anonymous:"),
        "the outsider's report was filed as an anonymous visit"
    );
}

/// Kimi's review of G-4 round 2, finding 1: a signed-in visitor of a public app counts in the
/// app's bucket, and the visitor's own bucket follows the person, not the app session (a new
/// sign-in gives no new allowance).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signed_in_visitors_of_a_public_app_count_in_its_limits() {
    let w = World::with(Opts {
        report_limits: Some(ReportLimits {
            reports_per_visitor: 1,
            reports_per_app: 2,
            ..ReportLimits::default()
        }),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (a, host) = public_app(&w, "plaza", "board").await;
    let elsewhere = w.seed_tenant("globex").await.unwrap();
    let outsider = w.seed_user(&elsewhere, "ines").await.unwrap();
    let (cookies, _, page) = signed_in(&w, &outsider, &host).await;
    let (report, csrf) = report_session(&w, &host, &cookies, &page).await;
    let r = file(&w, &report, &csrf, &[("description", "first")]).await;
    assert_eq!(r.status, 201, "{}", r.text());
    // A new app session of the same person: the person's allowance is spent.
    let (cookies, _, page) = signed_in(&w, &outsider, &host).await;
    let (report, csrf) = report_session(&w, &host, &cookies, &page).await;
    let r = file(&w, &report, &csrf, &[("description", "second")]).await;
    assert_eq!(r.status, 429, "{}", r.text());
    // An anonymous visitor files the app's second report; then the app's bucket is full for a
    // signed-in person too.
    let (report, csrf) = report_session(&w, &host, "", "").await;
    assert_eq!(
        file(&w, &report, &csrf, &[("description", "third")])
            .await
            .status,
        201
    );
    let other = w.seed_user(&elsewhere, "olev").await.unwrap();
    let (cookies, _, page) = signed_in(&w, &other, &host).await;
    let (report, csrf) = report_session(&w, &host, &cookies, &page).await;
    let r = file(&w, &report, &csrf, &[("description", "fourth")]).await;
    assert_eq!(r.status, 429, "{}", r.text());
    assert_eq!(w.app_reports(&a).await.unwrap().len(), 2);
}

// ---------------------------------------------------------------------------- addresses

/// A handoff from the client address `from` (the gateway's peer in the tests is the loopback
/// address, a local proxy, so it takes the last `X-Forwarded-For` address, as behind Caddy),
/// with the cookie header `cookies`, after the press on `page` (none when empty): the answer.
async fn handoff_from(
    w: &World,
    host: &str,
    from: &str,
    cookies: &str,
    page: &str,
) -> gateway::Resp {
    let st = state();
    let named = match page {
        "" => String::new(),
        page => press_report(w.gateway, host, cookies, from, page, "").await,
    };
    let mut req = Req::get(
        host,
        &format!("/.ruum/v1/reports/handoff?state={st}{named}"),
    )
    .header("Sec-Fetch-Mode", "navigate")
    .header("Sec-Fetch-Dest", "document")
    .header("X-Forwarded-For", from);
    if !cookies.is_empty() {
        req = req.header("Cookie", cookies);
    }
    send(w, req).await
}

/// The code of a fresh page (what a client that makes its own sends).
fn fresh_visit() -> String {
    ruum_gateway::session::random_value()
}

/// A report session from the client address `from` with a fresh page, and the filing
/// from `files_from`: the filing's status.
async fn report_from(w: &World, host: &str, from: &str, files_from: &str) -> u16 {
    let h = handoff_from(w, host, from, "", &fresh_visit()).await;
    assert_eq!(h.status, 302, "{}", h.text());
    let location = url::Url::parse(h.header("location").unwrap()).unwrap();
    let code = location
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();
    let st = location
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned();
    let r = send(
        w,
        Req::post(PLATFORM, "/.ruum-report/v1/session")
            .header("Cookie", &format!("__Host-ruum_report_state={st}"))
            .header("X-Forwarded-For", files_from)
            .json(&json!({ "code": code, "state": st })),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.text());
    let cookie = cookie_value(&r, "__Host-ruum_report").unwrap();
    let csrf = r.json().unwrap()["csrf_token"]
        .as_str()
        .unwrap()
        .to_string();
    let (ct, body) = form(&[("description", "from an address")]);
    send(
        w,
        Req::post(PLATFORM, "/.ruum-report/v1/reports")
            .header("Cookie", &format!("__Host-ruum_report={cookie}"))
            .header("Ruum-Report-Csrf", &csrf)
            .header("Content-Type", &ct)
            .header("X-Forwarded-For", files_from)
            .body(body),
    )
    .await
    .status
}

/// Backlog T-233 (card REPORT-LIM): an anonymous client that names a fresh page (or
/// none) on each request gets no fresh allowance: its client address has a bucket of its own,
/// for handoffs and for reports. Another address still has its own allowance, and the app's
/// budget is not used up by the one client.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fresh_visit_cookie_gives_no_fresh_allowance() {
    let w = World::with(Opts {
        report_limits: Some(ReportLimits {
            handoffs_per_address: 6,
            reports_per_address: 2,
            ..ReportLimits::default()
        }),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (a, host) = public_app(&w, "plaza", "board").await;
    // Reports: two from one address (each with a fresh page), then 429.
    assert_eq!(
        report_from(&w, &host, "203.0.113.7", "203.0.113.7").await,
        201
    );
    assert_eq!(
        report_from(&w, &host, "203.0.113.7", "203.0.113.7").await,
        201
    );
    assert_eq!(
        report_from(&w, &host, "203.0.113.7", "203.0.113.7").await,
        429
    );
    // The filing counts the address that files: another address files on.
    assert_eq!(
        report_from(&w, &host, "203.0.113.7", "198.51.100.4").await,
        201
    );
    assert_eq!(w.app_reports(&a).await.unwrap().len(), 3);
    // Handoffs: the address made 4 so far; 2 more with fresh pages or none, then 429.
    assert_eq!(
        handoff_from(&w, &host, "203.0.113.7", "", &fresh_visit())
            .await
            .status,
        302
    );
    assert_eq!(
        handoff_from(&w, &host, "203.0.113.7", "", "").await.status,
        302
    );
    for page in [fresh_visit(), String::new(), fresh_visit()] {
        assert_eq!(
            handoff_from(&w, &host, "203.0.113.7", "", &page)
                .await
                .status,
            429,
            "a fresh page got past the address's bucket"
        );
    }
    // The address is the one that the local proxy added last; an address the client put in
    // front of it is not.
    assert_eq!(
        handoff_from(&w, &host, "198.51.100.9, 203.0.113.7", "", "")
            .await
            .status,
        429
    );
    assert_eq!(
        handoff_from(&w, &host, "203.0.113.7, 198.51.100.9", "", "")
            .await
            .status,
        302
    );
}

/// Backlog T-233 (card REPORT-LIM): an IPv6 client counts by its `/64`, and the prefixes of one
/// `/48` share a larger bucket, so a home network with many `/64` prefixes gets no allowance
/// per prefix. Another `/48` has its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ipv6_clients_count_by_prefix() {
    let w = World::with(Opts {
        report_limits: Some(ReportLimits {
            handoffs_per_address: 2,
            handoffs_per_network: 3,
            ..ReportLimits::default()
        }),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (_, host) = public_app(&w, "plaza", "board").await;
    let h = |from: &'static str| {
        let (w, host) = (&w, host.clone());
        async move {
            handoff_from(w, &host, from, "", &fresh_visit())
                .await
                .status
        }
    };
    // One /64: two hosts share its bucket of 2.
    assert_eq!(h("2001:db8:1:1::1").await, 302);
    assert_eq!(h("2001:db8:1:1:ffff::2").await, 302);
    assert_eq!(h("2001:db8:1:1::3").await, 429);
    // Another /64 of the same /48: the /48's bucket of 3 holds.
    assert_eq!(h("2001:db8:1:2::1").await, 302);
    assert_eq!(h("2001:db8:1:3::1").await, 429);
    assert_eq!(h("2001:db8:1:ff::1").await, 429);
    // Another /48 has its own buckets.
    assert_eq!(h("2001:db8:2:1::1").await, 302);
    // An IPv4-mapped address counts as its IPv4 address (no /48 bucket).
    assert_eq!(h("::ffff:203.0.113.7").await, 302);
    assert_eq!(h("203.0.113.7").await, 302);
    assert_eq!(h("203.0.113.7").await, 429);
}

/// Card REPORT-LIM: a signed-in visitor counts by the pairwise subject, not by the address, so
/// the people of one office (one address) do not share one allowance.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signed_in_visitors_do_not_count_by_address() {
    let w = World::with(Opts {
        report_limits: Some(ReportLimits {
            handoffs_per_address: 1,
            ..ReportLimits::default()
        }),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (_, host) = public_app(&w, "plaza", "board").await;
    let elsewhere = w.seed_tenant("globex").await.unwrap();
    let u = w.seed_user(&elsewhere, "ines").await.unwrap();
    let (cookies, _, page) = signed_in(&w, &u, &host).await;
    assert_eq!(
        handoff_from(&w, &host, "203.0.113.7", "", "").await.status,
        302
    );
    assert_eq!(
        handoff_from(&w, &host, "203.0.113.7", "", "").await.status,
        429
    );
    for _ in 0..3 {
        assert_eq!(
            handoff_from(&w, &host, "203.0.113.7", &cookies, &page)
                .await
                .status,
            302
        );
    }
}

/// Card REPORT-LIM (Kimi round 1, finding 3): without the connection's peer the gateway does not
/// know the client address, so an anonymous handoff and an anonymous filing fail closed (`503`)
/// and count nowhere, and the refused filing releases its session. (`ruum_gateway::serve` always
/// sets the peer; the request here goes to the handler without it.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_client_address_anonymous_reports_fail_closed() {
    let w = World::new().await.unwrap();
    let (a, host) = public_app(&w, "plaza", "board").await;
    let direct = |req: axum::http::Request<axum::body::Body>| {
        ruum_gateway::handle(axum::extract::State(w.gw.clone()), req)
    };
    let before = w.gw.reports.sizes();
    let st = state();
    let r = direct(
        axum::http::Request::get(format!("/.ruum/v1/reports/handoff?state={st}"))
            .header("host", &host)
            .header("sec-fetch-mode", "navigate")
            .header("sec-fetch-dest", "document")
            .header("x-forwarded-for", "203.0.113.7")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(r.status(), 503, "a handoff without a client address");
    assert_eq!(w.gw.reports.sizes(), before, "the refused handoff counted");
    // A session made with an address; its filing without one is refused and releases it.
    let (cookie, csrf) = report_session(&w, &host, "", "").await;
    // No report window exists yet: a refused filing that counted would make some (Kimi round 2).
    let before = w.gw.reports.sizes();
    let (ct, body) = form(&[("description", "no address")]);
    let r = direct(
        axum::http::Request::post("/.ruum-report/v1/reports")
            .header("host", PLATFORM)
            .header("cookie", &cookie)
            .header("ruum-report-csrf", &csrf)
            .header("content-type", &ct)
            .body(axum::body::Body::from(body))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status(), 503, "a filing without a client address");
    assert_eq!(w.gw.reports.sizes(), before, "the refused filing counted");
    assert!(w.app_reports(&a).await.unwrap().is_empty());
    let r = file(&w, &cookie, &csrf, &[("description", "with an address")]).await;
    assert_eq!(r.status, 201, "the session was not released: {}", r.text());
}

/// When the telemetry reads of the space are busy, a preview and a report are not available
/// (`503`), nothing is stored, and the same report session sends the report later.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_report_can_be_sent_again_after_busy_telemetry_reads() {
    let w = World::new().await.unwrap();
    let (a, host) = public_app(&w, "plaza", "board").await;
    let (cookie, csrf) = report_session(&w, &host, "", "").await;
    let telemetry = &w.state.services.telemetry;
    let tenant = World::tenant_id(&a.tenant).unwrap();
    let busy: Vec<_> = std::iter::from_fn(|| telemetry.permit_visit(tenant).ok()).collect();
    assert!(!busy.is_empty());
    let r = send(
        &w,
        Req::get(PLATFORM, "/.ruum-report/v1/preview")
            .header("Cookie", &cookie)
            .header("Ruum-Report-Csrf", &csrf),
    )
    .await;
    assert_eq!(r.status, 503, "{}", r.text());
    let r = file(&w, &cookie, &csrf, &[("description", "while busy")]).await;
    assert_eq!(r.status, 503, "{}", r.text());
    assert!(w.app_reports(&a).await.unwrap().is_empty());
    drop(busy);
    let r = file(&w, &cookie, &csrf, &[("description", "sent again")]).await;
    assert_eq!(r.status, 201, "{}", r.text());
    assert_eq!(w.app_reports(&a).await.unwrap().len(), 1);
}

/// Card REPORT-6 (Kimi, findings 2 and 3): the answer to a handoff and to a filing says where the
/// client address of that request came from, never the address: also when a bucket is full
/// (`429`) and without a report session (`401`), so the staging check needs no free allowance.
/// A request that is refused before its address counts has no such header.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_answer_says_where_the_client_address_came_from() {
    let w = World::with(Opts {
        report_limits: Some(ReportLimits {
            handoffs_per_app: 1,
            ..ReportLimits::default()
        }),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (_, host) = public_app(&w, "plaza", "board").await;
    let source = |r: &gateway::Resp| r.header("ruum-report-address").map(str::to_string);
    for (from, status, want) in [
        ("203.0.113.7", 302, "forwarded"),
        ("198.51.100.4", 429, "forwarded"),
        ("not-an-address", 429, "proxy"),
    ] {
        let r = handoff_from(&w, &host, from, "", "").await;
        assert_eq!((r.status, source(&r).as_deref()), (status, Some(want)));
    }
    for (from, want) in [("203.0.113.7", "forwarded"), ("not-an-address", "proxy")] {
        let r = send(
            &w,
            Req::post(PLATFORM, "/.ruum-report/v1/reports").header("X-Forwarded-For", from),
        )
        .await;
        assert_eq!((r.status, source(&r).as_deref()), (401, Some(want)));
    }
    let r = send(
        &w,
        Req::get(
            &host,
            &format!("/.ruum/v1/reports/handoff?state={}", state()),
        )
        .header("X-Forwarded-For", "203.0.113.7"),
    )
    .await;
    assert_eq!((r.status, source(&r)), (400, None), "not a navigation");
}

// ---------------------------------------------------------------------------- replicas

/// A request to the gateway replica at `addr`.
async fn send_at(addr: std::net::SocketAddr, req: Req) -> gateway::Resp {
    gateway::http::send(addr, &req, Duration::from_secs(20))
        .await
        .expect("gateway response")
}

/// The handoff on the replica `first`: the code and the state.
async fn handoff_at(first: std::net::SocketAddr, host: &str) -> (String, String) {
    let st = state();
    let h = send_at(
        first,
        Req::get(host, &format!("/.ruum/v1/reports/handoff?state={st}"))
            .header("Sec-Fetch-Mode", "navigate")
            .header("Sec-Fetch-Dest", "document"),
    )
    .await;
    assert_eq!(h.status, 302, "{}", h.text());
    let location = url::Url::parse(h.header("location").unwrap()).unwrap();
    let code = location
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();
    (code, st)
}

/// `createReportSession` on the replica `at`.
async fn redeem_at(at: std::net::SocketAddr, code: &str, st: &str) -> gateway::Resp {
    send_at(
        at,
        Req::post(PLATFORM, "/.ruum-report/v1/session")
            .header("Cookie", &format!("__Host-ruum_report_state={st}"))
            .json(&json!({ "code": code, "state": st })),
    )
    .await
}

/// A report session made by a handoff on `first` and redeemed on `second`: the report cookie
/// header and the CSRF token.
async fn session_across(
    first: std::net::SocketAddr,
    second: std::net::SocketAddr,
    host: &str,
) -> (String, String) {
    let (code, st) = handoff_at(first, host).await;
    let r = redeem_at(second, &code, &st).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let cookie = cookie_value(&r, "__Host-ruum_report").unwrap();
    let csrf = r.json().unwrap()["csrf_token"]
        .as_str()
        .unwrap()
        .to_string();
    (format!("__Host-ruum_report={cookie}"), csrf)
}

async fn preview_at(at: std::net::SocketAddr, cookie: &str, csrf: &str) -> gateway::Resp {
    send_at(
        at,
        Req::get(PLATFORM, "/.ruum-report/v1/preview")
            .header("Cookie", cookie)
            .header("Ruum-Report-Csrf", csrf),
    )
    .await
}

async fn file_at(
    at: std::net::SocketAddr,
    cookie: &str,
    csrf: &str,
    description: &str,
) -> gateway::Resp {
    let (ct, body) = form(&[("description", description)]);
    send_at(
        at,
        Req::post(PLATFORM, "/.ruum-report/v1/reports")
            .header("Cookie", cookie)
            .header("Ruum-Report-Csrf", csrf)
            .header("Content-Type", &ct)
            .body(body),
    )
    .await
}

/// Card GW-SHARED (backlog T-235): a report that starts on one gateway replica goes on and ends
/// on the other: the code made on A is redeemed on B (once), the session made on B previews and
/// files on A, and the filed report ends the session on both. The app's limit counts the
/// reports of both replicas together.
async fn replicas_share_reports(w: &World) {
    let (a, b) = (w.gateway, w.gateway2.expect("a second replica"));
    let (app, host) = public_app(w, "plaza", "board").await;
    // The code of A, redeemed on B; a second try on A finds it spent.
    let (code, st) = handoff_at(a, &host).await;
    let r = redeem_at(b, &code, &st).await;
    assert_eq!(r.status, 201, "{}", r.text());
    assert_eq!(redeem_at(a, &code, &st).await.status, 400, "a spent code");
    // The session of B previews on A and on B, and files on A.
    let (cookie, csrf) = session_across(a, b, &host).await;
    let p = preview_at(a, &cookie, &csrf).await;
    assert_eq!(p.status, 200, "{}", p.text());
    assert_eq!(preview_at(b, &cookie, &csrf).await.status, 200);
    // The CSRF token is checked on every replica.
    assert_eq!(preview_at(b, &cookie, "guess").await.status, 403);
    let r = file_at(a, &cookie, &csrf, "filed across replicas").await;
    assert_eq!(r.status, 201, "{}", r.text());
    // The report ended the session on both replicas.
    assert_eq!(preview_at(b, &cookie, &csrf).await.status, 401);
    assert_eq!(preview_at(a, &cookie, &csrf).await.status, 401);
    // The app's bucket (2 reports) counts both replicas: one more on B, then A refuses.
    let (cookie, csrf) = session_across(b, a, &host).await;
    assert_eq!(file_at(b, &cookie, &csrf, "second").await.status, 201);
    let (cookie, csrf) = session_across(a, b, &host).await;
    let r = file_at(a, &cookie, &csrf, "third").await;
    assert_eq!(r.status, 429, "{}", r.text());
    let (cookie, csrf) = session_across(b, a, &host).await;
    assert_eq!(file_at(b, &cookie, &csrf, "fourth").await.status, 429);
    assert_eq!(w.app_reports(&app).await.unwrap().len(), 2);
}

fn two_replica_limits() -> ReportLimits {
    ReportLimits {
        reports_per_app: 2,
        ..ReportLimits::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_report_starts_on_one_replica_and_ends_on_another() {
    let store: Arc<dyn ReportStore> = Arc::new(MemoryReportStore::new());
    let w = World::with(Opts {
        report_limits: Some(two_replica_limits()),
        report_store: Some(store.clone()),
        replica_store: Some(store),
        ..Opts::default()
    })
    .await
    .unwrap();
    replicas_share_reports(&w).await;
}

/// The control of the case above: two replicas that keep the state each in their own process
/// (the state before card GW-SHARED) lose the code of the other replica.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replicas_without_a_shared_store_lose_the_handoff() {
    let w = World::with(Opts {
        replica_store: Some(Arc::new(MemoryReportStore::new())),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (a, b) = (w.gateway, w.gateway2.unwrap());
    let (_, host) = public_app(&w, "plaza", "board").await;
    let (code, st) = handoff_at(a, &host).await;
    assert_eq!(redeem_at(b, &code, &st).await.status, 400);
}

/// Codes and sessions expire on every replica: a code of A is refused on B after its life, and
/// a session of A answers 401 on B after its life.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codes_and_sessions_expire_on_every_replica() {
    let store: Arc<dyn ReportStore> = Arc::new(MemoryReportStore::new());
    let w = World::with(Opts {
        report_store: Some(store.clone()),
        replica_store: Some(store),
        report_session_ttl: Some(Duration::from_secs(2)),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (a, b) = (w.gateway, w.gateway2.unwrap());
    let (_, host) = public_app(&w, "plaza", "board").await;
    let (code, st) = handoff_at(a, &host).await;
    let (cookie, csrf) = session_across(a, b, &host).await;
    assert_eq!(preview_at(b, &cookie, &csrf).await.status, 200);
    // The world's codes live 2 s, its sessions 2 s here.
    tokio::time::sleep(Duration::from_millis(2300)).await;
    assert_eq!(
        redeem_at(b, &code, &st).await.status,
        400,
        "an expired code"
    );
    assert_eq!(
        preview_at(a, &cookie, &csrf).await.status,
        401,
        "an expired session"
    );
}

/// The same on Postgres (migration 0045): two stores on two pools of one database, as two
/// replicas with two processes have.
#[sqlx::test(migrations = "../../migrations")]
async fn replicas_share_reports_through_postgres(pool: sqlx::PgPool) {
    let tokens =
        ruum_gateway::token::UserTokenSigner::from_seed("https://ruum.localhost", [5u8; 32])
            .unwrap();
    let second = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    let w = World::with(Opts {
        report_limits: Some(two_replica_limits()),
        report_store: Some(Arc::new(PgReportStore::new(pool.clone(), &tokens))),
        replica_store: Some(Arc::new(PgReportStore::new(second, &tokens))),
        ..Opts::default()
    })
    .await
    .unwrap();
    replicas_share_reports(&w).await;
    // Another tenant's buckets are its own: its report goes through on the full store.
    let (a, b) = (w.gateway, w.gateway2.unwrap());
    let (_, other) = public_app(&w, "market", "stall").await;
    let (cookie, csrf) = session_across(b, a, &other).await;
    assert_eq!(
        file_at(a, &cookie, &csrf, "another tenant").await.status,
        201
    );
}

/// Review of GW-SHARED, finding 1: while another session holds the lock of the report windows
/// (a stuck or flooded store), a handoff answers `503` within a few seconds through the
/// store's own pool with its bounded waits, and the app itself still answers.
#[sqlx::test(migrations = "../../migrations")]
async fn a_stuck_report_store_fails_the_handoff_fast(pool: sqlx::PgPool) {
    let tokens =
        ruum_gateway::token::UserTokenSigner::from_seed("https://ruum.localhost", [6u8; 32])
            .unwrap();
    let report_pool = PgReportStore::pool_options()
        .connect_with(PgReportStore::connect_options(
            (*pool.connect_options()).clone(),
        ))
        .await
        .unwrap();
    let w = World::with(Opts {
        report_store: Some(Arc::new(PgReportStore::new(report_pool, &tokens))),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (_, host) = public_app(&w, "plaza", "board").await;
    assert_eq!(bare_handoff(&w, &host).await, 302);
    let mut holder = pool.acquire().await.unwrap();
    sqlx::query("select pg_advisory_lock(7262401, 3)")
        .execute(&mut *holder)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let flood: Vec<_> = (0..12)
        .map(|_| {
            let (addr, host) = (w.gateway, host.clone());
            tokio::spawn(async move {
                let st = state();
                send_at(
                    addr,
                    Req::get(&host, &format!("/.ruum/v1/reports/handoff?state={st}"))
                        .header("Sec-Fetch-Mode", "navigate")
                        .header("Sec-Fetch-Dest", "document"),
                )
                .await
                .status
            })
        })
        .collect();
    // The app answers while the handoffs wait.
    let page = send(&w, Req::get(&host, "/")).await;
    assert_eq!(page.status, 200, "{}", page.text());
    for f in flood {
        assert_eq!(f.await.unwrap(), 503, "a handoff passed a held lock");
    }
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "the handoffs waited {:?}",
        started.elapsed()
    );
    sqlx::query("select pg_advisory_unlock_all()")
        .execute(&mut *holder)
        .await
        .unwrap();
    assert_eq!(bare_handoff(&w, &host).await, 302);
}

// ---------------------------------------------------------------------------- full shared store

/// A handoff on the replica `at` without cookies: the code and the state, or `None` for `429`.
async fn try_handoff_at(at: std::net::SocketAddr, host: &str) -> Option<(String, String)> {
    let st = state();
    let h = send_at(
        at,
        Req::get(host, &format!("/.ruum/v1/reports/handoff?state={st}"))
            .header("Sec-Fetch-Mode", "navigate")
            .header("Sec-Fetch-Dest", "document"),
    )
    .await;
    match h.status {
        429 => None,
        302 => {
            let location = url::Url::parse(h.header("location").unwrap()).unwrap();
            let code = location
                .query_pairs()
                .find(|(k, _)| k == "code")
                .unwrap()
                .1
                .into_owned();
            Some((code, st))
        }
        s => panic!("a handoff answered {s}: {}", h.text()),
    }
}

/// Backlog T-234 (card REPORT-LIM): the full-map cases on the shared store, with two replicas
/// on two pools of one database. A tenant at its share is refused; a full map lets go only the
/// requesting tenant's own oldest code, or refuses a tenant that holds none; no request of one
/// tenant ends another tenant's code or session, whichever replica it reaches.
#[sqlx::test(migrations = "../../migrations")]
async fn a_full_shared_store_degrades_per_tenant(pool: sqlx::PgPool) {
    let tokens =
        ruum_gateway::token::UserTokenSigner::from_seed("https://ruum.localhost", [7u8; 32])
            .unwrap();
    let second = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    let w = World::with(Opts {
        report_limits: Some(ReportLimits {
            // Six entries a map, four of one tenant (the window maps too: three tenants hold
            // two scope windows each).
            max_pending: 6,
            pending_per_tenant: 4,
            ..ReportLimits::default()
        }),
        report_store: Some(Arc::new(PgReportStore::new(pool.clone(), &tokens))),
        replica_store: Some(Arc::new(PgReportStore::new(second, &tokens))),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (a, b) = (w.gateway, w.gateway2.unwrap());
    let (_, first) = public_app(&w, "plaza", "board").await;
    let (_, second_host) = public_app(&w, "market", "stall").await;
    let (_, third) = public_app(&w, "bazaar", "kiosk").await;
    // The first tenant has a live report session (in the session map) before the flood.
    let (cookie, csrf) = session_across(a, b, &first).await;
    // The first tenant takes its share (4) of the codes, on both replicas; a fifth is refused.
    let mut held = Vec::new();
    for (i, at) in [a, b, a, b].into_iter().enumerate() {
        held.push(
            try_handoff_at(at, &first)
                .await
                .unwrap_or_else(|| panic!("code {i}")),
        );
    }
    assert!(try_handoff_at(b, &first).await.is_none(), "past the share");
    // The second tenant takes the last two places: the map is full (6).
    let (old_code, old_state) = try_handoff_at(b, &second_host).await.unwrap();
    let (kept_code, kept_state) = try_handoff_at(a, &second_host).await.unwrap();
    // A tenant that holds no code is refused on both replicas, and only it.
    assert!(
        try_handoff_at(a, &third).await.is_none(),
        "a tenant with no code"
    );
    assert!(
        try_handoff_at(b, &third).await.is_none(),
        "a tenant with no code"
    );
    // The second tenant's new code lets go its own oldest code, never the first tenant's.
    let (new_code, new_state) = try_handoff_at(a, &second_host).await.unwrap();
    assert_eq!(
        redeem_at(b, &old_code, &old_state).await.status,
        400,
        "its own oldest"
    );
    // The first tenant's report session lived through it all, and files (which ends it, so the
    // session map has room for the sessions of the codes below).
    assert_eq!(preview_at(b, &cookie, &csrf).await.status, 200);
    assert_eq!(
        file_at(a, &cookie, &csrf, "after the flood").await.status,
        201
    );
    // Every code of the first tenant is still good, on the other replica.
    for (i, (code, st)) in held.iter().enumerate() {
        let r = redeem_at(if i % 2 == 0 { b } else { a }, code, st).await;
        assert_eq!(r.status, 201, "code {i} of the first tenant: {}", r.text());
    }
    for (code, st) in [(kept_code, kept_state), (new_code, new_state)] {
        let r = redeem_at(b, &code, &st).await;
        assert_eq!(r.status, 201, "{}", r.text());
    }
    // With codes free again, the third tenant gets one.
    assert!(try_handoff_at(a, &third).await.is_some());
}

/// Card REPORT-LIM (backlog T-233), on Postgres: the address buckets of an anonymous visitor
/// (an IPv6 `/64` and `/48`, with a page: five buckets in one call) count across both
/// replicas, and the table holds keyed hashes, never the address.
#[sqlx::test(migrations = "../../migrations")]
async fn address_buckets_are_shared_and_hold_no_address(pool: sqlx::PgPool) {
    let tokens =
        ruum_gateway::token::UserTokenSigner::from_seed("https://ruum.localhost", [8u8; 32])
            .unwrap();
    let second = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    let w = World::with(Opts {
        report_limits: Some(ReportLimits {
            handoffs_per_address: 3,
            ..ReportLimits::default()
        }),
        report_store: Some(Arc::new(PgReportStore::new(pool.clone(), &tokens))),
        replica_store: Some(Arc::new(PgReportStore::new(second, &tokens))),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (a, b) = (w.gateway, w.gateway2.unwrap());
    let (_, host) = public_app(&w, "plaza", "board").await;
    let from = "2001:db8:7:7::42";
    let at = |r: std::net::SocketAddr| {
        let host = host.clone();
        async move {
            let st = state();
            let page = press_report(r, &host, "", from, &fresh_visit(), "").await;
            send_at(
                r,
                Req::get(
                    &host,
                    &format!("/.ruum/v1/reports/handoff?state={st}{page}"),
                )
                .header("Sec-Fetch-Mode", "navigate")
                .header("Sec-Fetch-Dest", "document")
                .header("X-Forwarded-For", from),
            )
            .await
            .status
        }
    };
    assert_eq!(at(a).await, 302);
    assert_eq!(at(b).await, 302);
    assert_eq!(at(a).await, 302);
    assert_eq!(at(b).await, 429, "a fresh page on the other replica");
    assert_eq!(at(a).await, 429);
    // The rows: buckets of 32 bytes; none is the address, a prefix of it or a plain hash.
    // Row-level security is forced: read with the system flag, as the functions do.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("select set_config('ruum.system', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let buckets: Vec<Vec<u8>> = sqlx::query_scalar("select bucket from gateway_report_windows")
        .fetch_all(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert!(buckets.len() >= 5, "{}", buckets.len());
    let ip: std::net::Ipv6Addr = from.parse().unwrap();
    let octets = ip.octets();
    for b in &buckets {
        assert_eq!(b.len(), 32);
        assert!(
            !b.windows(6).any(|w| w == &octets[..6]),
            "a bucket holds the address prefix"
        );
        for plain in [from.as_bytes(), &octets[..], &octets[..8], &octets[..6]] {
            assert_ne!(&b[..], blake3::hash(plain).as_bytes());
        }
    }
}

/// Kimi review of REPORT-LIM: one client floods a tenant's handoff past its address limit
/// (every request is refused, but each one is a call of the shared store and takes its lock),
/// while a visitor of another tenant gets a handoff, a session and files a report on the same
/// replica, through the store's own small pool. The flood holds at most one of the pool's
/// connections at a time (`ReportLimits::admits_per_tenant_at_once`).
#[sqlx::test(migrations = "../../migrations")]
async fn a_refused_flood_of_one_tenant_never_stops_another_tenants_reports(pool: sqlx::PgPool) {
    let tokens =
        ruum_gateway::token::UserTokenSigner::from_seed("https://ruum.localhost", [9u8; 32])
            .unwrap();
    let report_pool = PgReportStore::pool_options()
        .connect_with(PgReportStore::connect_options(
            (*pool.connect_options()).clone(),
        ))
        .await
        .unwrap();
    let w = World::with(Opts {
        report_limits: Some(ReportLimits {
            handoffs_per_address: 1,
            ..ReportLimits::default()
        }),
        report_store: Some(Arc::new(PgReportStore::new(report_pool, &tokens))),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (_, flooded) = public_app(&w, "plaza", "board").await;
    let (b, other) = public_app(&w, "market", "stall").await;
    // The flooding client uses up its address's allowance first.
    assert_eq!(
        handoff_from(&w, &flooded, "198.51.100.66", "", "")
            .await
            .status,
        302
    );
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flood: Vec<_> = (0..32)
        .map(|_| {
            let (addr, host, stop) = (w.gateway, flooded.clone(), stop.clone());
            tokio::spawn(async move {
                let mut seen = Vec::new();
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let st = state();
                    let r = send_at(
                        addr,
                        Req::get(&host, &format!("/.ruum/v1/reports/handoff?state={st}"))
                            .header("Sec-Fetch-Mode", "navigate")
                            .header("Sec-Fetch-Dest", "document")
                            .header("X-Forwarded-For", "198.51.100.66"),
                    )
                    .await;
                    seen.push(r.status);
                }
                seen
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Another tenant's visitor reports while the flood goes on.
    let started = std::time::Instant::now();
    assert_eq!(
        report_from(&w, &other, "203.0.113.5", "203.0.113.5").await,
        201
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the other tenant's report waited {:?}",
        started.elapsed()
    );
    assert!(
        flood.iter().any(|f| !f.is_finished()),
        "the flood ended before the report"
    );
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut refused = 0;
    for f in flood {
        for status in f.await.unwrap() {
            // Refused by the address limit (429) or not given a turn (503); never let through.
            assert!(
                matches!(status, 429 | 503),
                "a flooded handoff answered {status}"
            );
            refused += 1;
        }
    }
    assert!(refused > 32, "the flood sent {refused} requests");
    assert_eq!(w.app_reports(&b).await.unwrap().len(), 1);
}
