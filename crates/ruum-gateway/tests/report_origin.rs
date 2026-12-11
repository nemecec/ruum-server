//! End-to-end tests of card G-4 (the report origin): the real `ruum-gateway` listener -> the
//! real `ruum-api` internal listener -> `ruum-core` (issues, telemetry raw copies) on the
//! in-memory services. The T-6 cases of the report origin run in `t6_world.rs`; these tests add
//! what a case cannot see: the raw copy of a signed-in batch (backlog T-168), the preview's own
//! values, `include` into the issue, the CSRF header, other origins and the limits.

mod support;

use support::*;

use ruum_core::apps::settings::SettingsInput;
use ruum_gateway::reports::ReportLimits;
use ruum_testkit::gateway::{self, Access, Env, GatewayWorld, Req};
use serde_json::{Value, json};
use std::time::Duration;

const PLATFORM: &str = "ruum.localhost";

async fn send(w: &World, req: Req) -> gateway::Resp {
    gateway::http::send(w.gateway, &req, Duration::from_secs(20))
        .await
        .expect("gateway response")
}

/// Signs `u` in on `host`: the cookie header (session and visit) and the visit's value.
async fn signed_in(w: &World, u: &gateway::User, host: &str) -> (String, String) {
    let (target, nonce) = code_for(w, u, host).await;
    let cb = w
        .gateway_get(host, &target, Some(&format!("__Host-ruum_auth={nonce}")))
        .await
        .unwrap();
    assert_eq!(cb.status, 302);
    let session = cookie_value(&cb, "__Host-ruum_app").expect("app session cookie");
    let first = w
        .gateway_get(host, "/", Some(&format!("__Host-ruum_app={session}")))
        .await
        .unwrap();
    let visit = cookie_value(&first, "__Host-ruum_visit").expect("visit cookie");
    (
        format!("__Host-ruum_app={session}; __Host-ruum_visit={visit}"),
        visit,
    )
}

fn state() -> String {
    format!("{}{}", uuid::Uuid::now_v7().simple(), "statestate")
}

/// The handoff (a top-level navigation) and `createReportSession`: the report cookie header
/// and the CSRF token, and the cookies the handoff set on the app origin.
async fn report_session(w: &World, host: &str, cookies: &str) -> (String, String, String) {
    let st = state();
    let mut req = Req::get(host, &format!("/.ruum/v1/reports/handoff?state={st}"))
        .header("Sec-Fetch-Mode", "navigate");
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
    let visit = cookie_value(&h, "__Host-ruum_visit")
        .map(|v| format!("__Host-ruum_visit={v}"))
        .unwrap_or_default();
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
    (format!("__Host-ruum_report={cookie}"), csrf, visit)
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
    let (cookies, visit) = signed_in(&w, &u, &host).await;
    let r = send(
        &w,
        Req::post(&host, "/.ruum/v1/telemetry")
            .header("Cookie", &cookies)
            .json(
                &json!({ "events": [{ "kind": "error", "at": "2026-01-01T00:00:00Z",
                "template": "Cannot save {order}", "fields": { "order": "g4-order-42" } }] }),
            ),
    )
    .await;
    assert_eq!(r.status, 202);
    // T-168: the signed-in batch kept a raw copy, and its locator is in the visit map.
    assert_eq!(w.gw.visits.records(&visit).len(), 1);

    let (report, csrf, _) = report_session(&w, &host, &cookies).await;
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

    let filed = file(
        &w,
        &report,
        &csrf,
        &[
            ("description", "Saving an order fails"),
            ("choices", "{\"order\":\"include\"}"),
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
    assert!(
        body["issue_id"].is_string(),
        "a guest of the tenant sees the issue: {body}"
    );
    assert_eq!(body["receipt_token"], Value::Null);
    let reports = w.app_reports(&a).await.unwrap();
    assert_eq!(reports.len(), 1);
    let rep = &reports[0];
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
    let (report, csrf, visit) = report_session(&w, &host, "").await;
    let r = file(&w, &report, &csrf, &[("description", "first")]).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let token = r.json().unwrap()["receipt_token"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(token.starts_with("ruum_rcpt_"));
    let (report, csrf, _) = report_session(&w, &host, &visit).await;
    let r = file(&w, &report, &csrf, &[("description", "second")]).await;
    assert_eq!(r.status, 429);
    assert!(r.header("retry-after").is_some());
    // Another visitor files one more; the app's bucket is then full for every new visitor.
    let (report, csrf, _) = report_session(&w, &host, "").await;
    assert_eq!(
        file(&w, &report, &csrf, &[("description", "third")])
            .await
            .status,
        201
    );
    let (report, csrf, _) = report_session(&w, &host, "").await;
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
    let (report, csrf, _) = report_session(&w, &host, "").await;
    for parts in [
        vec![("choices", "{}")],
        vec![("description", "x"), ("choices", "[1]")],
        vec![("description", "x"), ("choices", "{\"a\":\"show\"}")],
        vec![("description", "x"), ("error_reference", "nope")],
        vec![("description", "x"), ("attach_logs", "maybe")],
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
