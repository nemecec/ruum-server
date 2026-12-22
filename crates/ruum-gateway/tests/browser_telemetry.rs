//! End-to-end tests of card G-2 (browser script and frontend telemetry): real `ruum-gateway`
//! HTTP listener -> real `ruum-api` internal listener -> real `ruum-core` `TelemetryService` ->
//! `MemoryTelemetryStore`.

mod support;

use support::*;

use ruum_core::apps::settings::{SettingsInput, TelemetryMode, WidgetInput};
use ruum_core::runtime::Environment as RuntimeEnv;
use ruum_core::telemetry::{
    ATTR_ROLLBACK_SIGNAL, ATTR_SOURCE, ATTR_USER, ATTR_VISIT, LogOrigin, Signal, StoredValue,
    TelemetryFilter, TelemetryStore as _, attr, counts_for_rollback, is_browser_log, log_origin,
    log_trace_id,
};
use ruum_gateway::session::{VisitSite, page_visit};
use ruum_gateway::telemetry::{
    BUILT_SCRIPT, DROPPED_TOO_LONG, MAX_BATCH_BYTES, MAX_FORWARD_BYTES, TelemetryConfig,
    TelemetryRateLimits,
};
use ruum_testkit::gateway::{self, Access, Env, GatewayWorld, Relation, Req};
use serde_json::json;
use std::time::Duration;

/// Signs `u` in: the cookie header, the session secret and the code of a page.
async fn sign_in_cookies(w: &World, u: &gateway::User, host: &str) -> (String, String, String) {
    let (target, nonce) = code_for(w, u, host).await;
    let cb = w
        .gateway_get(host, &target, Some(&format!("__Host-ruum_auth={nonce}")))
        .await
        .unwrap();
    assert_eq!(cb.status, 302);
    let session = cookie_value(&cb, "__Host-ruum_app").expect("app session cookie");
    let page = ruum_gateway::session::random_value();
    (format!("__Host-ruum_app={session}"), session, page)
}

/// The visit site of the live deployment of `a` (where the proxy would record its traces).
async fn live_site(w: &World, t: &gateway::Tenant, a: &gateway::App) -> VisitSite {
    let tenant = World::tenant_id(t).unwrap();
    let app = World::node_id(&a.id).unwrap();
    let row = w
        .state
        .services
        .apps
        .store()
        .get_app(tenant, app)
        .await
        .unwrap()
        .expect("the app row");
    VisitSite {
        tenant,
        app,
        deployment: row.live_deployment_id.expect("a live deployment"),
    }
}

async fn send_req(w: &World, req: Req) -> gateway::Resp {
    gateway::http::send(w.gateway, &req, Duration::from_secs(20))
        .await
        .expect("gateway response")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn privacy_mode_strips_queries_ips_cookies_bodies_and_form_values_end_to_end() {
    let w = World::new().await.unwrap();
    let (t, a, u, host) = app_scene(&w).await;
    let (cookies, session_secret, page) = sign_in_cookies(&w, &u, &host).await;

    // Script in privacy mode: served from the gateway, matches BUILT_SCRIPT, sets no cookies.
    let script = send_req(
        &w,
        Req::get(&host, "/.ruum/v1/script.js").header("Cookie", &cookies),
    )
    .await;
    assert_eq!(script.status, 200);
    assert!(
        script
            .header("content-type")
            .unwrap_or("")
            .contains("javascript")
    );
    assert!(script.set_cookies().is_empty(), "script sets no cookies");
    let script_text = script.text();
    assert!(script_text.contains(BUILT_SCRIPT));
    assert!(script_text.contains("\"mode\":\"privacy\""));
    assert!(script_text.contains("\"widget\":false"));

    // Send a text/plain batch (as navigator.sendBeacon does) containing privacy-sensitive data
    // plus full-mode-only events and Core Web Vitals.
    let now = ruum_core::now()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let payload = json!({
        "page": page,
        "visit": "forged-visit-g2",
        "app_id": uuid::Uuid::now_v7().to_string(),
        "tenant_id": uuid::Uuid::now_v7().to_string(),
        "resource": { "ruum.tenant": "forged-tenant" },
        "events": [
            {
                "kind": "error",
                "at": now,
                "route": "/plants/7?secret_q=abc123&email=kati@example.test#frag-secret",
                "message": format!("Boom at https://{host}/plants/7?secret_q=abc123#frag-secret from 203.0.113.42 and 2001:db8::9 cookie __Host-ruum_app={session_secret}"),
                "stack": format!("at boom (https://{host}/app.js?secret_q=abc123#frag-secret:14:9)"),
                "fields": {
                    "ip": "203.0.113.42",
                    "client_ip": "198.51.100.5",
                    "cookie": format!("__Host-ruum_app={session_secret}"),
                    "request_body": "secret-request-body-xyz",
                    "response_body": "secret-response-body-xyz",
                    "form_data": "secret-form-value-xyz",
                    "input_value": "hunter2-form-secret",
                    "visit": "forged-visit-g2",
                    "ruum.tenant": "forged-tenant",
                    "note": "https://example.test/p?secret_q=in-field"
                }
            },
            {
                "kind": "breadcrumb",
                "at": now,
                "route": "/plants/7?secret_q=bc",
                "message": "click button secret-breadcrumb-marker"
            },
            {
                "kind": "failed_request",
                "at": now,
                "route": "/plants/7",
                "message": "POST /api/save?secret_q=fr -> 500",
                "fields": { "method": "POST", "status": 500 }
            },
            {
                "kind": "web_vital",
                "at": now,
                "route": "/plants/7?secret_q=wv",
                "web_vital": { "name": "LCP", "value": 1234.5 }
            },
            {
                "kind": "web_vital",
                "at": now,
                "route": "/plants/7",
                "web_vital": { "name": "CLS", "value": 0.04 }
            }
        ]
    });
    let resp = send_req(
        &w,
        Req::post(&host, "/.ruum/v1/telemetry")
            .header("Cookie", &cookies)
            .header("Content-Type", "text/plain; charset=utf-8")
            .header("X-Forwarded-For", "203.0.113.99")
            .body(serde_json::to_vec(&payload).unwrap()),
    )
    .await;
    assert_eq!(resp.status, 202, "{}", resp.short_body());

    // Inspect the ENTIRE in-memory store dump byte-for-byte.
    let dump = String::from_utf8(w.telemetry_store.dump()).unwrap();
    for forbidden in [
        "secret_q",
        "abc123",
        "frag-secret",
        "kati@example.test",
        "203.0.113.42",
        "203.0.113.99",
        "198.51.100.5",
        "2001:db8::9",
        session_secret.as_str(),
        page.as_str(),
        "secret-request-body-xyz",
        "secret-response-body-xyz",
        "secret-form-value-xyz",
        "hunter2-form-secret",
        "forged-visit-g2",
        "forged-tenant",
        "secret-breadcrumb-marker",
    ] {
        assert!(
            !dump.contains(forbidden),
            "privacy leak: {forbidden:?} reached the telemetry store:\n{dump}"
        );
    }

    // Verify stored log record details and rollback/source markers.
    let tid = World::tenant_id(&t).unwrap();
    let aid = World::node_id(&a.id).unwrap();
    let mut filter = TelemetryFilter::app(aid);
    filter.origin = Some(LogOrigin::Frontend);
    let stored = w.telemetry_store.read(tid, &filter).await.unwrap();
    assert_eq!(
        stored.logs.len(),
        1,
        "privacy mode must drop breadcrumb and failed_request"
    );
    let log = &stored.logs[0];
    assert_eq!(log_origin(log), LogOrigin::Frontend);
    assert!(is_browser_log(log));
    assert!(!counts_for_rollback(log));
    assert_eq!(
        attr(&log.attributes, ATTR_SOURCE).and_then(StoredValue::as_text),
        Some("browser")
    );
    assert_eq!(
        attr(&log.attributes, ATTR_ROLLBACK_SIGNAL),
        Some(&StoredValue::Bool(false))
    );
    // The route has no query, and nobody classified it, so its segments are stand-ins (review
    // T-5, PV-3).
    let route = attr(&log.attributes, "url.path")
        .and_then(StoredValue::as_text)
        .unwrap_or("");
    let parts: Vec<&str> = route.split('/').collect();
    assert!(
        parts.len() == 3 && parts[1..].iter().all(|p| p.starts_with("<person ")),
        "{route}"
    );
    let stack = attr(&log.attributes, "exception.stacktrace")
        .and_then(StoredValue::as_text)
        .unwrap_or("");
    assert!(
        // The `?` where the query was cut stays (the core's secret check needs it).
        stack.contains(&format!("https://{host}/app.js?:14:9")),
        "stack should preserve file:line:col without query: {stack}"
    );
    assert!(
        attr(&log.attributes, ATTR_VISIT)
            .and_then(StoredValue::as_text)
            .is_some_and(|v| v.starts_with("v_"))
    );
    assert!(
        attr(&log.attributes, ATTR_USER)
            .and_then(StoredValue::as_text)
            .is_some_and(|u| u.starts_with("pairwise:"))
    );

    // Core Web Vitals stored as metrics and marked as non-rollback browser signals.
    let mut mf = TelemetryFilter::app(aid);
    mf.signal = Some(Signal::Metrics);
    let metrics = w.telemetry_store.read(tid, &mf).await.unwrap();
    let names: Vec<&str> = metrics.metrics.iter().map(|m| m.name.as_str()).collect();
    assert!(names.contains(&"browser.web_vitals.lcp"), "{names:?}");
    assert!(names.contains(&"browser.web_vitals.cls"), "{names:?}");
    for m in &metrics.metrics {
        assert_eq!(
            attr(&m.labels, ATTR_ROLLBACK_SIGNAL),
            Some(&StoredValue::Bool(false))
        );
    }

    // Privacy-mode drops were counted.
    let stats = w.gw.telemetry.stats.snapshot();
    assert_eq!(stats.dropped_privacy_events, 2);
    assert_eq!(stats.accepted_batches, 1);
    assert_eq!(stats.accepted_events, 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_mode_records_breadcrumbs_and_failed_requests_without_queries_or_bodies() {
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
                telemetry_mode: Some(TelemetryMode::Full),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();

    let (cookies, _, _) = sign_in_cookies(&w, &u, &host).await;
    let script = send_req(
        &w,
        Req::get(&host, "/.ruum/v1/script.js").header("Cookie", &cookies),
    )
    .await;
    assert_eq!(script.status, 200);
    assert!(script.text().contains("\"mode\":\"full\""));
    assert!(script.text().contains("\"ask\":true"), "a live app asks");

    let now = ruum_core::now()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    // Without the visitor's yes the gateway drops what only the full mode has (card CONSENT-1).
    for no in [json!({}), json!({ "agreed": false })] {
        let mut batch = json!({ "events": [
            { "kind": "breadcrumb", "at": now, "message": "click button Before" },
            { "kind": "failed_request", "at": now, "message": "GET /before -> 500" }
        ] });
        batch
            .as_object_mut()
            .unwrap()
            .extend(no.as_object().unwrap().clone());
        let resp = send_req(
            &w,
            Req::post(&host, "/.ruum/v1/telemetry")
                .header("Cookie", &cookies)
                .json(&batch),
        )
        .await;
        assert_eq!(resp.status, 202);
        assert!(w.telemetry_logs(&a).await.unwrap().is_empty());
    }
    let resp = send_req(
        &w,
        Req::post(&host, "/.ruum/v1/telemetry")
            .header("Cookie", &cookies)
            .json(&json!({
                "agreed": true,
                "events": [
                    {
                        "kind": "breadcrumb",
                        "at": now,
                        "route": "/orders?secret=1",
                        "message": "click button Save"
                    },
                    {
                        "kind": "failed_request",
                        "at": now,
                        "route": "/orders?secret=2",
                        "message": "POST /api/orders?secret=3 -> 502",
                        "fields": {
                            "method": "POST",
                            "status": 502,
                            "request_body": "never-store-body"
                        }
                    }
                ]
            })),
    )
    .await;
    assert_eq!(resp.status, 202);

    let logs = w.telemetry_logs(&a).await.unwrap();
    assert_eq!(logs.len(), 2);
    let dump = String::from_utf8(w.telemetry_store.dump()).unwrap();
    assert!(!dump.contains("secret="), "{dump}");
    assert!(!dump.contains("never-store-body"), "{dump}");
    // The label is personal until a person confirms its class (review T-5, PV-3).
    assert!(!dump.contains("Save"), "{dump}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preview_host_is_stored_as_preview_and_always_full() {
    let w = World::new().await.unwrap();
    let (t, a, u, live_host) = app_scene(&w).await;
    // Preview needs edit (`open_preview`). App stays in default `privacy` mode.
    w.grant(&u, &a, &Relation::Edit).await.unwrap();
    let prev = w
        .seed_deployment(
            &a,
            Env::Preview,
            &gateway::files(&[("index.html", b"preview")]),
            None,
        )
        .await
        .unwrap();
    let prev_host = format!("{}--garden.acme.{APPS_DOMAIN}", prev.short_id);
    let (prev_cookies, _, _) = sign_in_cookies(&w, &u, &prev_host).await;
    let (live_cookies, _, _) = sign_in_cookies(&w, &u, &live_host).await;

    // Preview script is always full even though the app setting is privacy.
    let script = send_req(
        &w,
        Req::get(&prev_host, "/.ruum/v1/script.js").header("Cookie", &prev_cookies),
    )
    .await;
    assert_eq!(script.status, 200);
    assert!(script.text().contains("\"mode\":\"full\""));
    assert!(
        script.text().contains("\"ask\":false"),
        "a preview does not"
    );

    let now = ruum_core::now()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let batch = json!({
        "events": [
            {
                "kind": "error",
                "at": now,
                "route": "/checkout",
                "message": "preview boom",
                "fields": { "customer": "same-person-value" }
            },
            {
                "kind": "breadcrumb",
                "at": now,
                "route": "/checkout",
                "message": "click button Pay"
            }
        ]
    });
    assert_eq!(
        send_req(
            &w,
            Req::post(&prev_host, "/.ruum/v1/telemetry")
                .header("Cookie", &prev_cookies)
                .json(&batch),
        )
        .await
        .status,
        202
    );
    assert_eq!(
        send_req(
            &w,
            Req::post(&live_host, "/.ruum/v1/telemetry")
                .header("Cookie", &live_cookies)
                .json(&batch),
        )
        .await
        .status,
        202
    );

    let tid = World::tenant_id(&t).unwrap();
    let aid = World::node_id(&a.id).unwrap();
    let mut pf = TelemetryFilter::app(aid);
    pf.environment = Some(RuntimeEnv::Preview);
    let preview_stored = w.telemetry_store.read(tid, &pf).await.unwrap();
    assert_eq!(
        preview_stored.logs.len(),
        2,
        "preview keeps both error and breadcrumb"
    );
    for l in &preview_stored.logs {
        assert_eq!(l.source.environment, RuntimeEnv::Preview);
        assert_eq!(l.source.deployment.to_string(), prev.id);
    }

    // Preview pseudonym key is isolated from live (O-2 finding 1).
    let mut lf = TelemetryFilter::app(aid);
    lf.environment = Some(RuntimeEnv::Live);
    let live_stored = w.telemetry_store.read(tid, &lf).await.unwrap();
    assert_eq!(live_stored.logs.len(), 1);
    let p_cust =
        attr(&preview_stored.logs[0].attributes, "customer").and_then(StoredValue::as_pseudonym);
    let l_cust =
        attr(&live_stored.logs[0].attributes, "customer").and_then(StoredValue::as_pseudonym);
    assert!(p_cust.is_some() && l_cust.is_some() && p_cust != l_cust);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn platform_refuses_without_session_and_public_accepts_anonymous() {
    let w = World::new().await.unwrap();
    let t = w.seed_tenant("acme").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let pub_app = w.seed_app(&t, "open", Access::Public).await.unwrap();
    let dep = w
        .seed_deployment(
            &pub_app,
            Env::Live,
            &gateway::files(&[("index.html", b"open")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&pub_app, &dep).await.unwrap();
    let pub_host = format!("open.acme.{APPS_DOMAIN}");

    let now = ruum_core::now()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let body = json!({
        "events": [{ "kind": "error", "at": now, "message": "anon error" }]
    });

    // Cross-origin request is refused (403).
    let cross = send_req(
        &w,
        Req::post(&pub_host, "/.ruum/v1/telemetry")
            .header("Origin", "https://evil.example")
            .json(&body),
    )
    .await;
    assert_eq!(cross.status, 403);
    // The same host on another port, over http, or two Origin headers: another origin
    // (independent review of G-2, finding 7).
    for origin in [
        format!("https://{pub_host}:4443"),
        format!("http://{pub_host}"),
    ] {
        let r = send_req(
            &w,
            Req::post(&pub_host, "/.ruum/v1/telemetry")
                .header("Origin", &origin)
                .json(&body),
        )
        .await;
        assert_eq!(r.status, 403, "{origin}");
    }
    let two = send_req(
        &w,
        Req::post(&pub_host, "/.ruum/v1/telemetry")
            .header("Origin", &format!("https://{pub_host}"))
            .header("Origin", &format!("https://{pub_host}"))
            .json(&body),
    )
    .await;
    assert_eq!(two.status, 403);

    // Same-origin anonymous request on approved public app succeeds (202) and sets no cookie.
    let ok = send_req(
        &w,
        Req::post(&pub_host, "/.ruum/v1/telemetry")
            .header("Origin", &format!("https://{pub_host}"))
            .json(&body),
    )
    .await;
    assert_eq!(ok.status, 202);
    assert!(ok.set_cookies().is_empty());

    let logs = w.telemetry_logs(&pub_app).await.unwrap();
    assert_eq!(logs.len(), 1);
    assert!(
        logs[0]["user"]
            .as_str()
            .unwrap_or("")
            .starts_with("anonymous:")
    );
    assert!(logs[0]["visit"].as_str().unwrap_or("").starts_with("v_"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batch_over_64kib_gets_413_and_over_50_events_gets_400() {
    let w = World::new().await.unwrap();
    let (_, a, u, host) = app_scene(&w).await;
    let (cookies, _, _) = sign_in_cookies(&w, &u, &host).await;

    let big = vec![b'a'; MAX_BATCH_BYTES + 1];
    let r = send_req(
        &w,
        Req::post(&host, "/.ruum/v1/telemetry")
            .header("Cookie", &cookies)
            .header("Content-Type", "application/json")
            .body(big),
    )
    .await;
    assert_eq!(r.status, 413);

    let now = ruum_core::now()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let too_many: Vec<_> = (0..51)
        .map(|i| json!({ "kind": "error", "at": now, "message": format!("e{i}") }))
        .collect();
    let r = send_req(
        &w,
        Req::post(&host, "/.ruum/v1/telemetry")
            .header("Cookie", &cookies)
            .json(&json!({ "events": too_many })),
    )
    .await;
    assert_eq!(r.status, 400);
    assert!(w.telemetry_logs(&a).await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rate_limits_return_429_and_count_dropped_events() {
    let opts = Opts {
        telemetry: TelemetryConfig {
            report_widget_enabled: false,
            limits: TelemetryRateLimits {
                visitor_batches_per_window: 2,
                visitor_events_per_window: 10,
                app_batches_per_window: 3,
                app_events_per_window: 20,
                anonymous_batches_per_window: 100,
                anonymous_events_per_window: 1_000,
                max_visitors: 100,
                max_apps: 100,
                window: Duration::from_secs(60),
            },
        },
        ..Opts::default()
    };
    let w = World::with(opts).await.unwrap();
    let (t, a, u1, host) = app_scene(&w).await;
    let u2 = w.seed_user(&t, "kati").await.unwrap();
    w.grant(&u2, &a, &Relation::View).await.unwrap();
    let (c1, _, _) = sign_in_cookies(&w, &u1, &host).await;
    let (c2, _, _) = sign_in_cookies(&w, &u2, &host).await;

    let now = ruum_core::now()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let batch = json!({
        "events": [
            { "kind": "error", "at": now, "message": "e1" },
            { "kind": "error", "at": now, "message": "e2" }
        ]
    });

    // Visitor 1: 2 batches pass, 3rd gets 429 (visitor limit).
    for _ in 0..2 {
        assert_eq!(
            send_req(
                &w,
                Req::post(&host, "/.ruum/v1/telemetry")
                    .header("Cookie", &c1)
                    .json(&batch),
            )
            .await
            .status,
            202
        );
    }
    let refused_v = send_req(
        &w,
        Req::post(&host, "/.ruum/v1/telemetry")
            .header("Cookie", &c1)
            .json(&batch),
    )
    .await;
    assert_eq!(refused_v.status, 429);
    assert!(refused_v.header("retry-after").is_some());

    // Visitor 2: 1 batch passes (app hits 3), 2nd gets 429 (app limit).
    assert_eq!(
        send_req(
            &w,
            Req::post(&host, "/.ruum/v1/telemetry")
                .header("Cookie", &c2)
                .json(&batch),
        )
        .await
        .status,
        202
    );
    let refused_a = send_req(
        &w,
        Req::post(&host, "/.ruum/v1/telemetry")
            .header("Cookie", &c2)
            .json(&batch),
    )
    .await;
    assert_eq!(refused_a.status, 429);

    let stats = w.gw.telemetry.stats.snapshot();
    assert_eq!(stats.dropped_rate_limit_batches, 2);
    assert_eq!(stats.dropped_rate_limit_events, 4);
    assert_eq!(w.telemetry_logs(&a).await.unwrap().len(), 6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trace_id_is_linked_only_when_the_page_proved_it() {
    let w = World::new().await.unwrap();
    let (t, a, u, host) = app_scene(&w).await;
    let (cookies, session_secret, page) = sign_in_cookies(&w, &u, &host).await;

    let known_trace = "0af7651916cd43dd8448eb211c80319c";
    let forged_trace = "11111111111111111111111111111111";
    let other_app_trace = "33333333333333333333333333333333";
    let here = live_site(&w, &t, &a).await;
    w.gw.visits.record(
        &page_visit(&page, Some(&session_secret)),
        Some(&session_secret),
        here,
        known_trace.to_owned(),
        true,
    );
    // The same page code traced on another app proves nothing here.
    let elsewhere = VisitSite {
        app: ruum_core::NodeId::new(),
        ..here
    };
    w.gw.visits.record(
        &page_visit(&page, Some(&session_secret)),
        Some(&session_secret),
        elsewhere,
        other_app_trace.to_owned(),
        true,
    );

    let now = ruum_core::now()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let resp = send_req(
        &w,
        Req::post(&host, "/.ruum/v1/telemetry")
            .header("Cookie", &cookies)
            .json(&json!({
                "page": page,
                "events": [
                    { "kind": "error", "at": now, "message": "known", "trace_id": known_trace },
                    { "kind": "error", "at": now, "message": "forged", "trace_id": forged_trace },
                    { "kind": "error", "at": now, "message": "other app", "trace_id": other_app_trace }
                ]
            })),
    )
    .await;
    assert_eq!(resp.status, 202);

    let tid = World::tenant_id(&t).unwrap();
    let aid = World::node_id(&a.id).unwrap();
    let stored = w
        .telemetry_store
        .read(tid, &TelemetryFilter::app(aid))
        .await
        .unwrap();
    assert_eq!(stored.logs.len(), 3);
    assert_eq!(log_trace_id(&stored.logs[0]), Some(known_trace));
    assert_eq!(log_trace_id(&stored.logs[1]), None);
    assert_eq!(log_trace_id(&stored.logs[2]), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn internal_telemetry_route_requires_the_gateway_credential() {
    let w = World::new().await.unwrap();
    let (t, a, _, _) = app_scene(&w).await;
    let url = format!("http://{}/internal/gateway/v1/telemetry", w.internal);
    let body = json!({
        "tenant_id": t.id,
        "app_id": a.id,
        "deployment_id": uuid::Uuid::now_v7().to_string(),
        "environment": "live",
        "visit": "v_fake",
        "user": "pairwise:fake",
        "events": []
    });
    let no_auth = w.http.post(&url).json(&body).send().await.unwrap();
    assert_eq!(no_auth.status().as_u16(), 401);
    let bad_auth = w
        .http
        .post(&url)
        .header("authorization", "Bearer wrong-credential-0123456789")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_auth.status().as_u16(), 401);
    assert!(w.telemetry_logs(&a).await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn report_widget_switch_is_off_by_default_and_respects_app_setting() {
    // 1. Default gateway: server switch is OFF, so platform app (widget enabled by default)
    //    still gets widget: false.
    let w_off = World::new().await.unwrap();
    let (_, _, _, host_off) = app_scene(&w_off).await;
    let r = send_req(&w_off, Req::get(&host_off, "/.ruum/v1/script.js")).await;
    assert_eq!(r.status, 200);
    assert!(r.text().contains("\"widget\":false"));

    // 2. Gateway with server switch ON: platform app gets widget: true; public app gets
    //    widget: false until a person turns it on (decision 0006 B-19).
    let w_on = World::with(Opts {
        telemetry: TelemetryConfig {
            report_widget_enabled: true,
            ..Default::default()
        },
        default_reports: true,
        ..Opts::default()
    })
    .await
    .unwrap();
    let (t, _, _, plat_host) = app_scene(&w_on).await;
    let r = send_req(&w_on, Req::get(&plat_host, "/.ruum/v1/script.js")).await;
    assert_eq!(r.status, 200);
    assert!(r.text().contains("\"widget\":true"));

    w_on.set_public_approval(&t, true).await.unwrap();
    let pub_app = w_on
        .seed_app(&t, "publicsite", Access::Public)
        .await
        .unwrap();
    let dep = w_on
        .seed_deployment(
            &pub_app,
            Env::Live,
            &gateway::files(&[("index.html", b"pub")]),
            None,
        )
        .await
        .unwrap();
    w_on.set_live(&pub_app, &dep).await.unwrap();
    let pub_host = format!("publicsite.acme.{APPS_DOMAIN}");
    let r = send_req(&w_on, Req::get(&pub_host, "/.ruum/v1/script.js")).await;
    assert_eq!(r.status, 200);
    assert!(r.text().contains("\"widget\":false"));

    // Manager turns widget on for a second public app (no cached DeploymentInfo).
    let pub_on = w_on
        .seed_app(&t, "publicwidget", Access::Public)
        .await
        .unwrap();
    let tid = World::tenant_id(&t).unwrap();
    let aid = World::node_id(&pub_on.id).unwrap();
    let ctx = w_on.owner_ctx(tid).unwrap();
    w_on.state
        .services
        .apps
        .update_settings(
            &ctx,
            aid,
            SettingsInput {
                report_widget: Some(WidgetInput {
                    enabled: Some(true),
                    position: None,
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let dep2 = w_on
        .seed_deployment(
            &pub_on,
            Env::Live,
            &gateway::files(&[("index.html", b"pub2")]),
            None,
        )
        .await
        .unwrap();
    w_on.set_live(&pub_on, &dep2).await.unwrap();
    let pub_on_host = format!("publicwidget.acme.{APPS_DOMAIN}");
    let r = send_req(&w_on, Req::get(&pub_on_host, "/.ruum/v1/script.js")).await;
    assert_eq!(r.status, 200);
    assert!(r.text().contains("\"widget\":true"));
}

/// Kimi review of G-2, findings 1 to 3: an IP address inside a route segment or a longer
/// token, a gateway cookie behind a `Cookie:` prefix, an app secret that an API echoed into an
/// error, and a `trace_id` field next to the verified trace ID.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ips_cookies_app_secrets_and_trace_fields_never_reach_the_store() {
    let w = World::new().await.unwrap();
    let (t, a, u, host) = app_scene(&w).await;
    let (cookies, session_secret, page) = sign_in_cookies(&w, &u, &host).await;
    let tid = World::tenant_id(&t).unwrap();
    let aid = World::node_id(&a.id).unwrap();

    // An entered secret that matches no secret pattern.
    let entered_value = "correct-horse-battery-staple-g2";
    let ctx = w.owner_ctx(tid).unwrap();
    w.state
        .services
        .apps
        .set_app_secret(
            &ctx,
            aid,
            "PAYMENT_KEY",
            ruum_core::apps::secrets::SetSecretInput {
                value: Some(ruum_core::runtime::SecretValue::new(entered_value)),
                preview: None,
            },
        )
        .await
        .unwrap();

    let known_trace = "0af7651916cd43dd8448eb211c80319c";
    let forged_trace = "22222222222222222222222222222222";
    let here = live_site(&w, &t, &a).await;
    w.gw.visits.record(
        &page_visit(&page, Some(&session_secret)),
        Some(&session_secret),
        here,
        known_trace.to_owned(),
        true,
    );
    let now = ruum_core::now()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let resp = send_req(
        &w,
        Req::post(&host, "/.ruum/v1/telemetry")
            .header("Cookie", &cookies)
            .json(&json!({
                "page": page,
                "events": [{
                    "kind": "error",
                    "at": now,
                    "route": format!("/clients/203.0.113.77/keys/{entered_value}"),
                    "message": format!(
                        "client=203.0.113.78 ip:10.9.8.7:8080 v6=2001:db8::77 \
                         Cookie:__Host-ruum_app={session_secret} key {entered_value} \
                         client=::1 peer=[::1]:443 net 2001:db8:77::"
                    ),
                    "stack": format!("Error: {entered_value}\n    at pay (https://{host}/app.js:3:7)"),
                    "trace_id": known_trace,
                    "fields": {
                        "trace_id": forged_trace,
                        "detail": format!("echo {entered_value}"),
                        "peer": "198.51.100.66"
                    }
                }]
            })),
    )
    .await;
    assert_eq!(resp.status, 202, "{}", resp.short_body());

    let dump = String::from_utf8(w.telemetry_store.dump()).unwrap();
    for forbidden in [
        "203.0.113.77",
        "203.0.113.78",
        "10.9.8.7",
        "2001:db8::77",
        "2001:db8:77::",
        "::1",
        "198.51.100.66",
        session_secret.as_str(),
        page.as_str(),
        entered_value,
        forged_trace,
    ] {
        assert!(
            !dump.contains(forbidden),
            "privacy leak: {forbidden:?} reached the telemetry store:\n{dump}"
        );
    }
    let stored = w
        .telemetry_store
        .read(tid, &TelemetryFilter::app(aid))
        .await
        .unwrap();
    assert_eq!(stored.logs.len(), 1);
    assert_eq!(log_trace_id(&stored.logs[0]), Some(known_trace));
}

/// Kimi re-check of G-2, finding 2: an anonymous client that makes a new well-formed page
/// code for every batch gets no bucket of its own: all anonymous batches share one bucket of
/// the app, so they cannot use up the whole app bucket.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn minted_page_codes_share_one_app_bucket() {
    let w = World::with(Opts {
        telemetry: TelemetryConfig {
            limits: TelemetryRateLimits {
                anonymous_batches_per_window: 3,
                ..TelemetryRateLimits::default()
            },
            ..Default::default()
        },
        ..Opts::default()
    })
    .await
    .unwrap();
    let t = w.seed_tenant("acme").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, "openshop", Access::Public).await.unwrap();
    let d = w
        .seed_deployment(
            &a,
            Env::Live,
            &gateway::files(&[("index.html", b"pub")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&a, &d).await.unwrap();
    let host = format!("openshop.acme.{APPS_DOMAIN}");
    let now = ruum_core::now()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let mut statuses = Vec::new();
    for i in 0..5u8 {
        // 43 base64url characters: the shape of a page code.
        let minted = format!("{:A<42}{}", "minted", (b'a' + i) as char);
        // Traced on another app (an attacker's own sandbox): no proof for this app.
        let elsewhere = VisitSite {
            app: ruum_core::NodeId::new(),
            ..live_site(&w, &t, &a).await
        };
        w.gw.visits.record(
            &minted,
            None,
            elsewhere,
            format!("{:032x}", u128::from(i) + 1),
            true,
        );
        let r = send_req(
            &w,
            Req::post(&host, "/.ruum/v1/telemetry")
                .json(&json!({ "page": minted, "events": [{ "kind": "error", "at": now, "message": "x" }] })),
        )
        .await;
        statuses.push(r.status);
    }
    assert_eq!(statuses, vec![202, 202, 202, 429, 429], "{statuses:?}");
    assert_eq!(
        w.gw.telemetry.stats.snapshot().dropped_rate_limit_batches,
        2
    );
}

/// Independent review of G-2, finding 5: one GET through the proxy gives a page a proof for
/// the visit map. A page traced on this very app still proves nothing: anonymous batches share
/// one bucket whatever their code, and signed-in visitors keep the rest of the app's bucket.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_visit_primed_on_the_same_app_still_shares_the_anonymous_bucket() {
    let w = World::with(Opts {
        telemetry: TelemetryConfig {
            limits: TelemetryRateLimits {
                anonymous_batches_per_window: 3,
                ..TelemetryRateLimits::default()
            },
            ..Default::default()
        },
        ..Opts::default()
    })
    .await
    .unwrap();
    let t = w.seed_tenant("acme").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, "openshop", Access::Public).await.unwrap();
    let d = w
        .seed_deployment(
            &a,
            Env::Live,
            &gateway::files(&[("index.html", b"pub")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&a, &d).await.unwrap();
    let host = format!("openshop.acme.{APPS_DOMAIN}");
    let here = live_site(&w, &t, &a).await;
    let now = ruum_core::now()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let mut statuses = Vec::new();
    for i in 0..5u8 {
        let minted = format!("{:A<42}{}", "primed", (b'a' + i) as char);
        // As the gateway keeps it for a page that proved a trace of this app.
        w.gw.visits.record(
            &minted,
            None,
            here,
            format!("{:032x}", u128::from(i) + 1),
            true,
        );
        let r = send_req(
            &w,
            Req::post(&host, "/.ruum/v1/telemetry")
                .json(&json!({ "page": minted, "events": [{ "kind": "error", "at": now, "message": "x" }] })),
        )
        .await;
        statuses.push(r.status);
    }
    assert_eq!(statuses, vec![202, 202, 202, 429, 429], "{statuses:?}");
}

/// Review of G-2, finding 1: browser field names never reach the app's seen-field list (the
/// person's publish approval, the tenant's per-minute budget, the app's row cap).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_field_names_are_not_recorded_as_seen_fields() {
    let w = World::new().await.unwrap();
    let t = w.seed_tenant("acme").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, "openshop", Access::Public).await.unwrap();
    let d = w
        .seed_deployment(
            &a,
            Env::Live,
            &gateway::files(&[("index.html", b"pub")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&a, &d).await.unwrap();
    let host = format!("openshop.acme.{APPS_DOMAIN}");
    let site = live_site(&w, &t, &a).await;
    let fields_store = w.state.services.telemetry.fields().clone();
    let before = fields_store
        .page(site.tenant, site.app, false, None, 10_000)
        .await
        .unwrap()
        .len();
    let now = ruum_core::now()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let events: Vec<_> = (0..50)
        .map(|e| {
            let fields: serde_json::Map<String, serde_json::Value> = (0..30)
                .map(|f| (format!("invented_{e}_{f}"), json!(1)))
                .collect();
            json!({ "kind": "error", "at": now, "message": "x", "fields": fields })
        })
        .collect();
    let r = send_req(
        &w,
        Req::post(&host, "/.ruum/v1/telemetry").json(&json!({ "events": events })),
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.short_body());
    assert_eq!(w.telemetry_logs(&a).await.unwrap().len(), 50);
    let after = fields_store
        .page(site.tenant, site.app, false, None, 10_000)
        .await
        .unwrap();
    assert_eq!(
        after.len(),
        before,
        "browser field names were recorded as seen"
    );
}

/// Independent review of G-2, findings 1 to 4, end to end: a secret longer than the message
/// limit, bare queries and fragments, a cookie header of any name, the visitor's raw cookies
/// without their names, and an IPv6 address that a letter touches never reach the store.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn long_secrets_bare_queries_any_cookie_and_touched_ipv6_never_reach_the_store() {
    assert_eq!(
        MAX_FORWARD_BYTES,
        ruum_api::internal::gateway::MAX_INTERNAL_TELEMETRY_BYTES
    );
    let w = World::new().await.unwrap();
    let (t, a, u, host) = app_scene(&w).await;
    let (cookies, session_secret, page) = sign_in_cookies(&w, &u, &host).await;
    let tid = World::tenant_id(&t).unwrap();
    let aid = World::node_id(&a.id).unwrap();
    // Longer than the message limit (2000), within the secret limit (8192); no secret pattern.
    let long_secret: String = (0..2100)
        .map(|i| (b'a' + (i * 7 % 26) as u8) as char)
        .collect();
    let ctx = w.owner_ctx(tid).unwrap();
    w.state
        .services
        .apps
        .set_app_secret(
            &ctx,
            aid,
            "LONG_KEY",
            ruum_core::apps::secrets::SetSecretInput {
                value: Some(ruum_core::runtime::SecretValue::new(long_secret.clone())),
                preview: None,
            },
        )
        .await
        .unwrap();
    // Secrets with a `?` and a `#` inside: the scrubbers cut there (Kimi re-check of the review
    // fixes, finding 1); neither the part before nor the part after may be stored.
    let q_secret = "quiet-lantern-orchard-g2?tail=after-q";
    let h_secret = "silent-meadow-harbor-g2#after-hash";
    // A cut form shorter than eight bytes (Kimi re-check 2 of the review fixes, finding 1).
    let s_secret = "kq7zw?tail-x9";
    for (name, value) in [
        ("Q_KEY", q_secret),
        ("H_KEY", h_secret),
        ("S_KEY", s_secret),
    ] {
        w.state
            .services
            .apps
            .set_app_secret(
                &ctx,
                aid,
                name,
                ruum_core::apps::secrets::SetSecretInput {
                    value: Some(ruum_core::runtime::SecretValue::new(value)),
                    preview: None,
                },
            )
            .await
            .unwrap();
    }
    let now = ruum_core::now()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let resp = send_req(
        &w,
        Req::post(&host, "/.ruum/v1/telemetry")
            .header("Cookie", &cookies)
            .json(&json!({
                "page": page,
                "events": [
                    { "kind": "error", "at": now, "message": format!("echo {long_secret}") },
                    {
                        "kind": "error",
                        "at": now,
                        "route": format!("/keys/{q_secret}"),
                        "message": format!("key={q_secret} and {h_secret}"),
                        "stack": format!("Error: {h_secret}\n    at f (https://{host}/a.js?{q_secret}:1:2)"),
                        "fields": { "detail": format!("got {q_secret}") }
                    },
                    {
                        "kind": "error",
                        "at": now,
                        "route": format!("/keys/{s_secret}"),
                        "message": format!("short key={s_secret} end")
                    },
                    {
                        "kind": "error",
                        "at": now,
                        "message": format!(
                            "q ?token=bare111 rel foo?token=rel222 frag #frag333 \
                             peer x2001:db8::99 raw {page} and {session_secret}"
                        ),
                        "stack": "Error\nCookie: session=cookie444",
                        "fields": { "detail": "Set-Cookie: sid=cookie555; Path=/" }
                    }
                ]
            })),
    )
    .await;
    assert_eq!(resp.status, 202, "{}", resp.short_body());
    let dump = String::from_utf8(w.telemetry_store.dump()).unwrap();
    for forbidden in [
        &long_secret[..64],
        &long_secret[1000..1064],
        "quiet-lantern-orchard",
        "after-q",
        "silent-meadow-harbor",
        "after-hash",
        "kq7zw",
        "tail-x9",
        "bare111",
        "rel222",
        "frag333",
        "2001:db8::99",
        "cookie444",
        "cookie555",
        session_secret.as_str(),
        page.as_str(),
    ] {
        assert!(
            !dump.contains(forbidden),
            "privacy leak: {forbidden:?} reached the telemetry store:\n{dump}"
        );
    }
    assert!(dump.contains(DROPPED_TOO_LONG), "{dump}");
}

/// Review of O-3a, finding 5: the gateway sends only the coarse browser family, in the request
/// envelope; the core stores it as `ruum.browser.name`. A page's own `browser.name` field and
/// the full User-Agent never reach the store.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_browser_family_comes_from_the_gateway_only() {
    let w = World::new().await.unwrap();
    let (t, a, u, host) = app_scene(&w).await;
    let (cookies, _, _) = sign_in_cookies(&w, &u, &host).await;
    let tid = World::tenant_id(&t).unwrap();
    let aid = World::node_id(&a.id).unwrap();
    let agent = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0 uniq-g2b";
    let now = ruum_core::now()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let resp = send_req(
        &w,
        Req::post(&host, "/.ruum/v1/telemetry")
            .header("Cookie", &cookies)
            .header("User-Agent", agent)
            .json(&json!({
                "events": [{
                    "kind": "error",
                    "at": now,
                    "message": "Cannot save order",
                    "stack": format!("Error: Cannot save order\n    at save (https://{host}/app.js:3:7)"),
                    "fields": { "browser.name": "ForgedBrowser" }
                }]
            })),
    )
    .await;
    assert_eq!(resp.status, 202, "{}", resp.short_body());
    let dump = String::from_utf8(w.telemetry_store.dump()).unwrap();
    assert!(!dump.contains("ForgedBrowser"));
    assert!(!dump.contains("uniq-g2b"));
    let stored = w
        .telemetry_store
        .read(tid, &TelemetryFilter::app(aid))
        .await
        .unwrap();
    assert_eq!(stored.logs.len(), 1);
    assert_eq!(
        attr(&stored.logs[0].attributes, "ruum.browser.name"),
        Some(&StoredValue::Text("Firefox".into()))
    );
}
