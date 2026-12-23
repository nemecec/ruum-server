//! The gateway cases of later cards (each in [`super::PENDING`] with its card): the proxy to a
//! sandbox, WebSockets and cold start (G-1b), the browser script and telemetry (G-2), the report
//! origin (G-4), receipts (X-2), partner keys (B-3) and custom domains (W-5).
//!
//! Where the world has the steps already, the body is the real check. Where a later card must
//! add a world step first, the body fails with [`plan`], which names the steps: the card that
//! removes the `PENDING` line writes the body (it can never pass by accident).

use super::echo::{WsOpen, ws_open};
use super::token::{Expect, verify_user_token};
use super::{
    Access, Ctx, Echo, Env, Fail, GatewayCase, REQUEST_TIMEOUT, Relation, Req, SIGN_IN_OR_REFUSED,
    WsEcho, check_security_headers, echoed, echoed_header, echoed_headers, expect_refusal, files,
    is_echo, page, scene,
};
use crate::{gw_check, gw_fail};
use serde_json::json;
use std::time::{Duration, Instant};

/// A trace ID sent by the visitor, which must never reach the app.
const SENT_TRACE_ID: &str = "0af7651916cd43dd8448eb211c80319c";

/// Decision 25: a cold start is answered within 3 s.
const COLD_START: Duration = Duration::from_secs(3);

/// A WebSocket upgrade of `host` from `origin`.
fn upgrade(host: &str, origin: &str) -> Req {
    Req::get(host, "/ws")
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header("Origin", origin)
}

/// A live platform app `slug` of a new tenant `tenant_slug` whose node22 deployment answers as
/// `upstream`, and its member `mari` with `view`, signed in. Returns the host and the cookie.
async fn sandbox_scene(
    cx: &Ctx,
    tenant_slug: &str,
    slug: &str,
    upstream: &str,
) -> Result<(String, String, super::Deployment), Fail> {
    let w = &cx.world;
    let t = w.seed_tenant(tenant_slug).await?;
    let u = w.seed_user(&t, "mari").await?;
    let a = w.seed_app(&t, slug, Access::Platform).await?;
    let d = w.seed_node_deployment(&a, Env::Live, upstream).await?;
    w.set_live(&a, &d).await?;
    w.grant(&u, &a, &Relation::View).await?;
    let host = cx.live_host(&a);
    let (jar, _) = cx.sign_in(&u, &host).await?;
    let cookie = jar
        .header_for(&host, "/")
        .ok_or_else(|| Fail::Failed(format!("the sign-in on {host} left no cookie")))?;
    Ok((host, cookie, d))
}

macro_rules! case {
    ($name:expr, $rule:expr, $source:expr, [$($op:expr),* $(,)?], |$cx:ident| $body:block) => {
        GatewayCase {
            name: $name,
            rule: $rule,
            source: $source,
            ops: &[$($op),*],
            run: |$cx: Ctx| -> futures::future::BoxFuture<'static, super::CaseResult> {
                Box::pin(async move $body)
            },
        }
    };
}

/// The body of a case whose world steps a later card adds: it fails and names the steps.
fn plan(card: &str, steps: &str) -> super::CaseResult {
    Err(Fail::Failed(format!(
        "planned case body: {card} writes it when it removes the PENDING line. Steps: {steps}"
    )))
}

/// A random value for a report `state` (43 base64url-like characters).
fn report_state() -> String {
    uuid::Uuid::now_v7().simple().to_string() + &uuid::Uuid::now_v7().simple().to_string()[21..]
}

/// The value of query parameter `name` of an absolute or relative URL.
fn query_value(url: &str, name: &str) -> Option<String> {
    let (_, q) = url.split_once('?')?;
    q.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == name).then(|| v.to_string())
    })
}

/// A page code as the browser script makes one: 43 base64url characters.
fn page_code(c: char) -> String {
    c.to_string().repeat(43)
}

/// The press of "Report a problem" on the page `page`: a form that opens a window. The reference to
/// the page, for the handoff.
async fn press_report(
    cx: &Ctx,
    jar: &mut super::Jar,
    host: &str,
    page: &str,
) -> Result<String, Fail> {
    let req = Req::post(host, "/.ruum/v1/reports/open")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-Dest", "document")
        .body(format!("page={page}&traces="));
    let label = req.label();
    let resp = cx.send_jar(jar, req).await?;
    gw_check!(
        resp.status == 200,
        "{label}: expected 200, got {}",
        resp.status
    );
    gw_check!(
        resp.set_cookies().is_empty(),
        "{label}: the press must set no cookie"
    );
    let text = resp.text();
    let reference = text
        .split_once("#page=")
        .and_then(|(_, rest)| rest.split('"').next())
        .ok_or_else(|| Fail::Failed(format!("{label}: no reference to the page")))?
        .to_string();
    cx.secret(&reference);
    Ok(reference)
}

/// The handoff on `host` with `jar`, `state` and the reference of a press (a top-level navigation): the code of the
/// redirect to the report page of the platform origin.
async fn handoff_code(
    cx: &Ctx,
    jar: &mut super::Jar,
    host: &str,
    state: &str,
    page: Option<&str>,
) -> Result<String, Fail> {
    let named = page.map_or_else(String::new, |p| format!("&page={p}"));
    let req = Req::get(
        host,
        &format!("/.ruum/v1/reports/handoff?state={state}{named}"),
    )
    .header("Sec-Fetch-Mode", "navigate")
    .header("Sec-Fetch-Dest", "document");
    let label = req.label();
    let resp = cx.send_jar(jar, req).await?;
    gw_check!(
        resp.status == 302,
        "{label}: expected 302, got {} {}",
        resp.status,
        resp.short_body()
    );
    let location = resp.header("location").unwrap_or("").to_string();
    gw_check!(
        location.starts_with(&format!("https://{}/report/callback?", cx.gw.platform_host)),
        "{label}: the handoff must go to the report page of the platform origin, got {location:?}"
    );
    gw_check!(
        query_value(&location, "state").as_deref() == Some(state),
        "{label}: the redirect must carry the state"
    );
    let code = query_value(&location, "code")
        .ok_or_else(|| Fail::Failed(format!("{label}: no code in {location:?}")))?;
    cx.secret(&code);
    Ok(code)
}

/// `createReportSession` with `code`, `state` and the state cookie `cookie_state`.
async fn redeem(
    cx: &Ctx,
    code: &str,
    state: &str,
    cookie_state: &str,
) -> Result<super::Resp, Fail> {
    let req = Req::post(&cx.gw.platform_host, "/.ruum-report/v1/session")
        .header(
            "Cookie",
            &format!("__Host-ruum_report_state={cookie_state}"),
        )
        .json(&json!({ "code": code, "state": state }));
    cx.send(req).await
}

/// A report session for the visitor of `jar` on `host`: the report cookie and the CSRF token.
async fn report_session(
    cx: &Ctx,
    jar: &mut super::Jar,
    host: &str,
    page: Option<&str>,
) -> Result<(String, String), Fail> {
    let state = report_state();
    let code = handoff_code(cx, jar, host, &state, page).await?;
    let resp = redeem(cx, &code, &state, &state).await?;
    gw_check!(
        resp.status == 201,
        "createReportSession: expected 201, got {} {}",
        resp.status,
        resp.short_body()
    );
    let cookie = resp
        .set_cookies()
        .iter()
        .filter_map(|c| super::http::SetCookie::parse(c))
        .find(|c| c.name == "__Host-ruum_report" && !c.value.is_empty())
        .ok_or_else(|| Fail::Failed("createReportSession set no __Host-ruum_report".into()))?;
    gw_check!(
        cookie.has("httponly") && cookie.has("secure"),
        "the report session cookie must be HttpOnly and Secure"
    );
    let body = resp.json().unwrap_or_default();
    let csrf = body["csrf_token"].as_str().unwrap_or("").to_string();
    gw_check!(
        !csrf.is_empty(),
        "createReportSession answered no csrf_token"
    );
    gw_check!(
        body["app_name"].is_string(),
        "createReportSession answered no app_name"
    );
    cx.secret(&csrf);
    Ok((format!("__Host-ruum_report={}", cookie.value), csrf))
}

/// A `multipart/form-data` body of text parts.
fn form(parts: &[(&str, &str)]) -> (String, String) {
    let b = "t6report";
    let mut body = String::new();
    for (name, value) in parts {
        body.push_str(&format!(
            "--{b}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        ));
    }
    body.push_str(&format!("--{b}--\r\n"));
    (format!("multipart/form-data; boundary={b}"), body)
}

/// `createAppReport` with the report session `(cookie, csrf)` and the text parts.
async fn file_report(
    cx: &Ctx,
    session: &(String, String),
    parts: &[(&str, &str)],
) -> Result<super::Resp, Fail> {
    let (content_type, body) = form(parts);
    let req = Req::post(&cx.gw.platform_host, "/.ruum-report/v1/reports")
        .header("Cookie", &session.0)
        .header("Ruum-Report-Csrf", &session.1)
        .header("Content-Type", &content_type)
        .body(body);
    cx.send(req).await
}

/// One browser error event with the field `order`.
fn browser_event(order: &str) -> serde_json::Value {
    // A time far in the past: the gateway takes its own time for it (G-2).
    json!({ "kind": "error", "at": "2026-01-01T00:00:00Z",
        "template": "Cannot save {order}", "fields": { "order": order } })
}

pub fn cases() -> Vec<GatewayCase> {
    vec![
        // ---- G-1b -------------------------------------------------------------------------
        case!(
            "proxy_reaches_a_running_sandbox",
            "A node22 deployment is reached through the proxy after the check, with the same \
             cleaning both ways as the test upstream",
            "STEP3 area 4 \"Gateway\" (G-1b); gateway.openapi.yaml \"The check of every request\" \
             3 and 4",
            [],
            |cx| {
                let e = Echo::start().await;
                let (host, cookie, _) = sandbox_scene(&cx, "acme", "garden", &e.url).await?;
                // request_headers_are_cleaned, against the sandbox.
                let forged_user = "forged-user-token-t6";
                let req = Req::get(&host, "/hello?x=1")
                    .header("Cookie", &format!("{cookie}; theme=dark"))
                    .header("Ruum-User", forged_user)
                    .header("ruum-tenant", "t6forged-tenant")
                    .header("RUUM-Request-Id", "t6forged-request-id")
                    .header("Ruum_User", "t6forged-underscore")
                    .header("X-Forwarded-For", "203.0.113.7")
                    .header("X-Forwarded-Host", "t6forged.example")
                    .header("Forwarded", "for=203.0.113.7;host=t6forged.example")
                    .header("X-Real-IP", "203.0.113.7")
                    .header("tracestate", "t6=forged")
                    .header("baggage", "t6forged=1")
                    .header(
                        "traceparent",
                        &format!("00-{SENT_TRACE_ID}-b7ad6b7169203331-01"),
                    )
                    .header("Keep-Alive", "timeout=5")
                    .header("Proxy-Authorization", "Basic dDZmb3JnZWQ6eA==")
                    .header("TE", "trailers")
                    .header("Upgrade", "h2c")
                    .header("Connection", "close, X-Drop-Me, Ruum-User, traceparent")
                    .header("X-Drop-Me", "t6forged-dropme")
                    .header("X-Keep", "t6-kept");
                let label = req.label();
                let resp = cx.send(req).await?;
                let v = echoed(&label, &resp)?;
                gw_check!(
                    v["target"] == "/hello?x=1",
                    "{label}: the app got the target {}",
                    v["target"]
                );
                for (n, val) in echoed_headers(&v) {
                    let l = n.to_ascii_lowercase();
                    if (l.starts_with("ruum-") || l.starts_with("ruum_"))
                        && l != "ruum-user"
                        && l != "ruum-request-id"
                    {
                        gw_fail!("{label}: the app got the header {n}");
                    }
                    for dropped in [
                        "x-forwarded-",
                        "forwarded",
                        "x-real-ip",
                        "tracestate",
                        "baggage",
                        "keep-alive",
                        "proxy-authorization",
                        "te",
                        "x-drop-me",
                        "upgrade",
                    ] {
                        let hit = if dropped.ends_with('-') {
                            l.starts_with(dropped)
                        } else {
                            l == dropped
                        };
                        gw_check!(!hit, "{label}: the app got the header {n}");
                    }
                    gw_check!(
                        !val.contains("t6forged")
                            && !val.contains(forged_user)
                            && !val.contains("203.0.113.7")
                            && !val.contains(SENT_TRACE_ID),
                        "{label}: the app got a forged value in {n}"
                    );
                    if l == "cookie" {
                        gw_check!(
                            !val.to_ascii_lowercase().contains("ruum"),
                            "{label}: the app got a gateway cookie"
                        );
                    }
                }
                for own in ["ruum-user", "ruum-request-id", "traceparent"] {
                    let n = echoed_header(&v, own).len();
                    gw_check!(n == 1, "{label}: the app got {n} {own} headers");
                }
                gw_check!(
                    echoed_header(&v, "x-keep") == vec!["t6-kept".to_string()],
                    "{label}: an ordinary header did not pass unchanged"
                );
                gw_check!(
                    echoed_header(&v, "cookie") == vec!["theme=dark".to_string()],
                    "{label}: the app's own cookie did not pass alone: {:?}",
                    echoed_header(&v, "cookie")
                );
                gw_check!(
                    echoed_header(&v, "host") == vec![host.clone()],
                    "{label}: the app got the Host {:?}, expected its own host name",
                    echoed_header(&v, "host")
                );
                // app_set_cookie_for_ruum_names_is_dropped, against the sandbox.
                e.reply_with(&[
                    ("Set-Cookie", "ruum_app=t6bad1; Path=/"),
                    ("Set-Cookie", "__Host-ruum_app=t6bad2; Path=/; Secure"),
                    ("Set-Cookie", "RUUM_session=t6bad3"),
                    ("Set-Cookie", "=ruum_app=t6bad6"),
                    ("Set-Cookie", "t6bad8"),
                    ("Set-Cookie", "theme=t6ok1; Path=/"),
                    ("Content-Security-Policy", "default-src 'self'"),
                ]);
                let req = Req::get(&host, "/set").header("Cookie", &cookie);
                let label = req.label();
                let resp = cx.send(req).await?;
                echoed(&label, &resp)?;
                let sc = resp.set_cookies();
                gw_check!(
                    sc.iter().all(|c| !c.contains("t6bad")),
                    "{label}: the browser got an app cookie with a gateway name"
                );
                gw_check!(
                    sc.iter().any(|c| c.starts_with("theme=t6ok1")),
                    "{label}: the app's ordinary cookie did not pass"
                );
                check_security_headers(&label, &resp, Env::Live, &cx.gw.ui_origin)?;
                // Both answers came from the sandbox's app, and nothing else reached it.
                gw_check!(
                    e.hits() == 2,
                    "the app got {} requests, expected 2",
                    e.hits()
                );
                Ok(())
            }
        ),
        case!(
            "websockets_pass_after_the_check",
            "A WebSocket upgrade passes only after the use check; without a session it gets the \
             sign-in redirect or 401/403 and never reaches the app",
            "STEP3 area 4 \"Gateway\" (G-1b)",
            [],
            |cx| {
                let s = scene(&cx, true).await?;
                let req = Req::get(&s.host, "/ws")
                    .header("Connection", "Upgrade")
                    .header("Upgrade", "websocket")
                    .header("Sec-WebSocket-Version", "13")
                    .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==");
                let label = format!("{} without a session", req.label());
                let resp = cx.send(req).await?;
                expect_refusal(&label, &resp, SIGN_IN_OR_REFUSED)?;
                gw_check!(s.echo().hits() == 0, "{label}: the app got the upgrade");
                // A sandbox whose app is a WebSocket echo.
                let ws = WsEcho::start().await;
                let (host, cookie, _) = sandbox_scene(&cx, "beta", "orchard", &ws.url).await?;
                let own = format!("https://{host}");
                // Without a session: refused before the app.
                let req = upgrade(&host, &own);
                let label = format!("{} without a session (sandbox)", req.label());
                let resp = cx.send(req).await?;
                expect_refusal(&label, &resp, SIGN_IN_OR_REFUSED)?;
                gw_check!(ws.hits() == 0, "{label}: the app got the upgrade");
                // With the session: 101, and a frame comes back from the app.
                let req = upgrade(&host, &own).header("Cookie", &cookie);
                let label = format!("{} with the session", req.label());
                let mut c = match ws_open(cx.gw.addr, &req, REQUEST_TIMEOUT)
                    .await
                    .map_err(|e| Fail::Failed(format!("{label}: {e}")))?
                {
                    WsOpen::Open(_, c) => c,
                    WsOpen::Refused(r) => {
                        gw_fail!("{label}: expected 101, got {} {}", r.status, r.short_body())
                    }
                };
                c.send_text("t6-hello")
                    .await
                    .map_err(|e| Fail::Failed(format!("{label}: {e}")))?;
                let f = c
                    .recv(Duration::from_secs(5))
                    .await
                    .map_err(|e| Fail::Failed(format!("{label}: {e}")))?;
                gw_check!(
                    f.as_ref().map(|f| (f.opcode, f.text())) == Some((1, "t6-hello".to_string())),
                    "{label}: the echoed frame did not come back: {f:?}"
                );
                let seen = ws.seen();
                let up = seen.last().expect("the app saw the upgrade");
                gw_check!(
                    up.header_all("ruum-user").len() == 1,
                    "{label}: the app got {} Ruum-User headers",
                    up.header_all("ruum-user").len()
                );
                gw_check!(
                    up.header_all("cookie")
                        .iter()
                        .all(|c| !c.to_ascii_lowercase().contains("ruum")),
                    "{label}: the app got the gateway's cookie"
                );
                // From another origin, with the session: the gateway's 403.
                let before = ws.hits();
                for origin in ["https://evil.example", "null"] {
                    let req = upgrade(&host, origin).header("Cookie", &cookie);
                    let label = format!("{} from {origin}", req.label());
                    let resp = cx.send(req).await?;
                    expect_refusal(&label, &resp, &[403])?;
                }
                gw_check!(
                    ws.hits() == before,
                    "an upgrade from another origin reached the app"
                );
                Ok(())
            }
        ),
        case!(
            "a_cold_start_is_held_and_answered",
            "A request to a stopped app is held while it starts and answered (decision 25: 3 s), \
             never dropped",
            "STEP3 area 4 \"Gateway\" (G-1b); decision 0006 G point 3",
            [],
            |cx| {
                let e = Echo::start().await;
                let (host, cookie, d) = sandbox_scene(&cx, "acme", "garden", &e.url).await?;
                // Positive control: the running app answers.
                let req = Req::get(&host, "/before").header("Cookie", &cookie);
                let label = req.label();
                echoed(&label, &cx.send(req).await?)?;
                cx.world.stop_instance(&d).await?;
                let req = Req::get(&host, "/after-stop").header("Cookie", &cookie);
                let label = format!("{} after the stop", req.label());
                let t = Instant::now();
                let resp = cx.send(req).await?;
                let took = t.elapsed();
                let v = echoed(&label, &resp)?;
                gw_check!(
                    v["target"] == "/after-stop",
                    "{label}: the app got {}",
                    v["target"]
                );
                gw_check!(
                    took <= COLD_START,
                    "{label}: answered after {} ms, decision 25 says {} ms",
                    took.as_millis(),
                    COLD_START.as_millis()
                );
                gw_check!(
                    e.hits() == 2,
                    "the app got {} requests, expected 2",
                    e.hits()
                );
                Ok(())
            }
        ),
        // ---- G-2 --------------------------------------------------------------------------
        case!(
            "the_browser_script_is_served",
            "GET /.ruum/v1/script.js answers the script (text/javascript) from the gateway, \
             never the app",
            "gateway.openapi.yaml /.ruum/v1/script.js",
            ["getBrowserScript"],
            |cx| {
                let s = scene(&cx, true).await?;
                let req = Req::get(&s.host, "/.ruum/v1/script.js");
                let label = req.label();
                let resp = cx.send_jar(&mut s.jar.clone(), req).await?;
                gw_check!(
                    resp.status == 200 && !is_echo(&resp),
                    "{label}: expected the gateway's script, got {}",
                    resp.status
                );
                let ct = resp.header("content-type").unwrap_or("");
                gw_check!(ct.contains("javascript"), "{label}: Content-Type {ct:?}");
                Ok(())
            }
        ),
        case!(
            "telemetry_of_a_platform_app_needs_a_session",
            "An app with access platform refuses a telemetry batch without an app session (401)",
            "gateway.openapi.yaml /.ruum/v1/telemetry",
            ["sendBrowserTelemetry"],
            |cx| {
                let s = scene(&cx, true).await?;
                let req = Req::post(&s.host, "/.ruum/v1/telemetry")
                    .json(&json!({"events": [{"kind": "error", "at": "2026-11-13T10:00:00Z"}]}));
                let label = req.label();
                let resp = cx.send(req).await?;
                expect_refusal(&label, &resp, &[401])?;
                Ok(())
            }
        ),
        case!(
            "telemetry_ignores_identity_in_the_body",
            "App, tenant, user and visit values in a telemetry body are ignored; the code of the \
             page only links the batches of one page, and no cookie is set",
            "gateway.openapi.yaml /.ruum/v1/telemetry and TelemetryBatch; decision 0006-13",
            ["sendBrowserTelemetry"],
            |cx| {
                let mut s = scene(&cx, true).await?;
                let other_tenant = cx.world.seed_tenant("beta").await?;
                let other_app = cx
                    .world
                    .seed_app(&other_tenant, "orchard", Access::Platform)
                    .await?;
                let page = page_code('i');
                cx.secret(&page);

                let forged_batch = |visit_claim: &str, msg: &str| {
                    json!({
                        "page": page,
                        "visit": visit_claim,
                        "visit_id": visit_claim,
                        "app": other_app.id,
                        "app_id": other_app.id,
                        "tenant": other_tenant.id,
                        "tenant_id": other_tenant.id,
                        "user": "pairwise:forged",
                        "resource": {
                            "ruum.tenant": other_tenant.id,
                            "ruum.app": other_app.id,
                            "ruum.visit": visit_claim,
                        },
                        "resourceAttributes": {
                            "ruum.tenant": other_tenant.id,
                            "ruum.app": other_app.id,
                        },
                        "events": [{
                            "kind": "error",
                            "at": "2026-11-13T10:00:00Z",
                            "route": "/plants?secret_q=1",
                            "message": msg,
                            "fields": {
                                "visit": visit_claim,
                                "visit_id": visit_claim,
                                "app_id": other_app.id,
                                "tenant_id": other_tenant.id,
                                "ruum.tenant": other_tenant.id,
                                "ruum.app": other_app.id,
                                "ruum.visit": visit_claim,
                                "ruum.user": "pairwise:forged",
                            }
                        }]
                    })
                };

                for (claim, msg) in [
                    ("forged-visit-t6-one", "t6 identity check one"),
                    ("forged-visit-t6-two", "t6 identity check two"),
                ] {
                    let req =
                        Req::post(&s.host, "/.ruum/v1/telemetry").json(&forged_batch(claim, msg));
                    let label = req.label();
                    let resp = cx.send_jar(&mut s.jar, req).await?;
                    gw_check!(
                        resp.status == 202,
                        "{label}: expected 202, got {} {}",
                        resp.status,
                        resp.short_body()
                    );
                    gw_check!(
                        resp.set_cookies().is_empty(),
                        "{label}: telemetry set a cookie"
                    );
                }

                let other_logs = cx.world.telemetry_logs(&other_app).await?;
                gw_check!(
                    other_logs.is_empty(),
                    "forged body wrote {} records to another tenant's app",
                    other_logs.len()
                );
                let logs = cx.world.telemetry_logs(&s.app).await?;
                gw_check!(
                    logs.len() == 2,
                    "expected 2 stored browser logs for the app, got {}",
                    logs.len()
                );
                let v0 = logs[0]["visit"].as_str().unwrap_or("");
                let v1 = logs[1]["visit"].as_str().unwrap_or("");
                gw_check!(
                    !v0.is_empty() && v0 == v1,
                    "both batches of one page must share one visit ID: {v0:?} vs {v1:?}"
                );
                gw_check!(
                    v0 != "forged-visit-t6-one" && v0 != "forged-visit-t6-two",
                    "the gateway took the visit from the body: {v0:?}"
                );
                gw_check!(
                    !v0.contains(&page),
                    "the page's own code reached stored records"
                );
                for rec in &logs {
                    gw_check!(
                        rec["tenant_id"] == s.tenant.id,
                        "tenant_id mismatch: {}",
                        rec["tenant_id"]
                    );
                    gw_check!(
                        rec["app_id"] == s.app.id,
                        "app_id mismatch: {}",
                        rec["app_id"]
                    );
                    gw_check!(
                        rec["deployment_id"] == s.live.id,
                        "deployment_id mismatch: {}",
                        rec["deployment_id"]
                    );
                    gw_check!(
                        rec["environment"] == "live",
                        "environment mismatch: {}",
                        rec["environment"]
                    );
                    gw_check!(rec["origin"] == "frontend", "origin: {}", rec["origin"]);
                    gw_check!(rec["source"] == "browser", "source: {}", rec["source"]);
                    gw_check!(
                        rec["rollback_signal"] == false,
                        "rollback_signal: {}",
                        rec["rollback_signal"]
                    );
                    let user = rec["user"].as_str().unwrap_or("");
                    gw_check!(
                        user.starts_with("pairwise:") && user != "pairwise:forged",
                        "unexpected user: {user:?}"
                    );
                    let raw = rec.to_string();
                    gw_check!(
                        !raw.contains("forged-visit-t6")
                            && !raw.contains(&other_app.id)
                            && !raw.contains(&other_tenant.id)
                            && !raw.contains("secret_q"),
                        "forged identity or query string leaked into stored record: {raw}"
                    );
                }
                Ok(())
            }
        ),
        // ---- G-4: the report origin --------------------------------------------------------
        case!(
            "the_handoff_needs_a_top_level_navigation",
            "/.ruum/v1/reports/handoff refuses a request whose Sec-Fetch-Mode is not navigate \
             (an app script cannot collect a code), and a navigation whose Sec-Fetch-Dest is \
             not document (a frame cannot collect a code; backlog T-235)",
            "gateway.openapi.yaml /.ruum/v1/reports/handoff; decision 0006-15",
            ["handOffAppReport"],
            |cx| {
                let s = scene(&cx, true).await?;
                let state = "t6statet6statet6statet6statet6st";
                for mode in ["cors", "no-cors", "same-origin"] {
                    // The destination of a window, so only the mode is wrong.
                    let req =
                        Req::get(&s.host, &format!("/.ruum/v1/reports/handoff?state={state}"))
                            .header("Sec-Fetch-Mode", mode)
                            .header("Sec-Fetch-Dest", "document");
                    let label = format!("{} with Sec-Fetch-Mode {mode}", req.label());
                    let resp = cx.send_jar(&mut s.jar.clone(), req).await?;
                    expect_refusal(&label, &resp, &[400])?;
                }
                // A navigation of a frame, an embed or without a destination (card GW-SHARED).
                for dest in [
                    Some("iframe"),
                    Some("frame"),
                    Some("embed"),
                    Some("empty"),
                    None,
                ] {
                    let mut req =
                        Req::get(&s.host, &format!("/.ruum/v1/reports/handoff?state={state}"))
                            .header("Sec-Fetch-Mode", "navigate");
                    if let Some(d) = dest {
                        req = req.header("Sec-Fetch-Dest", d);
                    }
                    let label = format!("{} with Sec-Fetch-Dest {dest:?}", req.label());
                    let resp = cx.send_jar(&mut s.jar.clone(), req).await?;
                    expect_refusal(&label, &resp, &[400])?;
                }
                Ok(())
            }
        ),
        case!(
            "an_app_script_cannot_read_the_report_preview",
            "The report preview answers only with the report session cookie and the CSRF \
             header: from the app origin (app session, no report session) the gateway refuses \
             it (400, 401, 403 or 404, never the app's answer), and on the platform origin \
             without a report session (401) or with a forged one (401 or 403)",
            "gateway.openapi.yaml /.ruum-report/v1/preview; decision 0006-15; STEP3 card T-6 \
             \"Done when\" (the report origin)",
            ["previewAppReport"],
            |cx| {
                let s = scene(&cx, true).await?;
                // The app origin does not serve the report paths at all.
                let req = Req::get(&s.host, "/.ruum-report/v1/preview")
                    .header("Ruum-Report-Csrf", "t6guess");
                let label = req.label();
                let resp = cx.send_jar(&mut s.jar.clone(), req).await?;
                expect_refusal(&label, &resp, &[400, 401, 403, 404])?;
                // The platform origin without a report session, and with a forged one.
                let p = cx.gw.platform_host.clone();
                let req =
                    Req::get(&p, "/.ruum-report/v1/preview").header("Ruum-Report-Csrf", "t6guess");
                let label = req.label();
                let resp = cx.send(req).await?;
                expect_refusal(&label, &resp, &[401])?;
                let req = Req::get(&p, "/.ruum-report/v1/preview")
                    .header("Cookie", "__Host-ruum_report=t6forged")
                    .header("Ruum-Report-Csrf", "t6guess");
                let label = req.label();
                let resp = cx.send(req).await?;
                expect_refusal(&label, &resp, &[401, 403])?;
                Ok(())
            }
        ),
        case!(
            "report_choices_are_refused_from_the_app_origin",
            "A report with include choices posted from the app origin (with the app session, no \
             report session and CSRF token) is refused by the gateway (on the app host 400, 401, \
             403 or 404; on the platform host 401 or 403; never the app's answer), and no report \
             is made; choices are accepted only on the report origin",
            "gateway.openapi.yaml /.ruum-report/v1/reports; decision 0006-15",
            ["createAppReport"],
            |cx| {
                let s = scene(&cx, true).await?;
                let body = "--t6b\r\nContent-Disposition: form-data; name=\"description\"\r\n\r\n\
                            broken\r\n--t6b\r\nContent-Disposition: form-data; \
                            name=\"choices\"\r\n\r\n{\"*\":\"include\"}\r\n--t6b--\r\n";
                let refusals: [(String, &[u16]); 2] = [
                    (s.host.clone(), &[400, 401, 403, 404]),
                    (cx.gw.platform_host.clone(), &[401, 403]),
                ];
                for (host, allowed) in refusals {
                    let req = Req::post(&host, "/.ruum-report/v1/reports")
                        .header("Content-Type", "multipart/form-data; boundary=t6b")
                        .header("Origin", &format!("https://{}", s.host))
                        .body(body);
                    let label = req.label();
                    let resp = cx.send_jar(&mut s.jar.clone(), req).await?;
                    expect_refusal(&label, &resp, allowed)?;
                }
                // A refusal status alone does not prove that nothing was filed.
                let reports = cx.world.app_reports(&s.app).await?;
                gw_check!(
                    reports.is_empty(),
                    "choices from the app origin filed a report: {reports:?}"
                );
                Ok(())
            }
        ),
        case!(
            "a_report_names_only_its_own_visit",
            "A report attaches only the records of the page whose button was pressed, never a \
             visit or trace that the client only names; the press sets the only cookie",
            "gateway.openapi.yaml /.ruum-report/v1/reports and \"Visits\"; decision 0006-15",
            ["openAppReport", "createReportSession", "createAppReport"],
            |cx| {
                let mut s = scene(&cx, true).await?;
                let other = cx.world.seed_user(&s.tenant, "toomas").await?;
                cx.world.grant(&other, &s.app, &Relation::View).await?;
                let (mut other_jar, _) = cx.sign_in(&other, &s.host).await?;
                // Both visitors browse and send telemetry: visitor 1 one error, visitor 2 three.
                let (mine, theirs) = (page_code('m'), page_code('t'));
                for (jar, code, events) in [
                    (&mut s.jar, &mine, vec![browser_event("t6-mine-1")]),
                    (
                        &mut other_jar,
                        &theirs,
                        vec![
                            browser_event("t6-theirs-1"),
                            browser_event("t6-theirs-2"),
                            browser_event("t6-theirs-3"),
                        ],
                    ),
                ] {
                    let r = cx.send_jar(jar, Req::get(&s.host, "/")).await?;
                    gw_check!(r.status == 200, "GET /: {}", r.status);
                    let req = Req::post(&s.host, "/.ruum/v1/telemetry")
                        .json(&json!({ "page": code, "events": events }));
                    let label = req.label();
                    let r = cx.send_jar(jar, req).await?;
                    gw_check!(r.status == 202, "{label}: expected 202, got {}", r.status);
                }
                let page = press_report(&cx, &mut s.jar, &s.host, &mine).await?;
                let session = report_session(&cx, &mut s.jar, &s.host, Some(&page)).await?;
                // The body names visitor 2's visit and a trace: the gateway never reads them.
                let context = json!({ "route": "/", "visit": theirs,
                    "trace_id": SENT_TRACE_ID })
                .to_string();
                let r = file_report(
                    &cx,
                    &session,
                    &[
                        ("description", "The save button does nothing"),
                        ("context", &context),
                        ("choices", "{\"*\":\"include\"}"),
                    ],
                )
                .await?;
                gw_check!(
                    r.status == 201,
                    "createAppReport: expected 201, got {} {}",
                    r.status,
                    r.short_body()
                );
                let reports = cx.world.app_reports(&s.app).await?;
                gw_check!(reports.len() == 1, "expected one report, got {reports:?}");
                gw_check!(
                    reports[0]["records"] == 1,
                    "the report must hold only visitor 1's record: {}",
                    reports[0]
                );
                let raw = reports[0].to_string();
                gw_check!(
                    !raw.contains("t6-theirs") && !raw.contains(&theirs),
                    "visitor 2's values or visit leaked into the report: {raw}"
                );
                // The session ends with the report.
                let again = file_report(&cx, &session, &[("description", "again")]).await?;
                expect_refusal("createAppReport after the report", &again, &[401])?;
                Ok(())
            }
        ),
        case!(
            "a_handoff_code_works_once_within_60_seconds",
            "createReportSession redeems a handoff code once, within 60 s, only with the \
             matching state cookie",
            "gateway.openapi.yaml /.ruum-report/v1/session",
            ["createReportSession", "handOffAppReport"],
            |cx| {
                let p = cx.gw.platform_host.clone();
                let req = Req::post(&p, "/.ruum-report/v1/session")
                    .json(&json!({"code": "t6made-up", "state": "t6made-up"}));
                let label = req.label();
                let resp = cx.send(req).await?;
                expect_refusal(&label, &resp, &[400])?;
                let mut s = scene(&cx, true).await?;
                // A real handoff, redeemed once.
                let state = report_state();
                let code = handoff_code(&cx, &mut s.jar, &s.host, &state, None).await?;
                let r = redeem(&cx, &code, &state, &state).await?;
                gw_check!(r.status == 201, "redeem: expected 201, got {}", r.status);
                let r = redeem(&cx, &code, &state, &state).await?;
                expect_refusal("the same code again", &r, &[400])?;
                // Without the state cookie, or with another state: refused.
                let state = report_state();
                let code = handoff_code(&cx, &mut s.jar, &s.host, &state, None).await?;
                let other = report_state();
                let r = redeem(&cx, &code, &other, &other).await?;
                expect_refusal("a code with another state", &r, &[400])?;
                let code = handoff_code(&cx, &mut s.jar, &s.host, &state, None).await?;
                let r = redeem(&cx, &code, &state, &other).await?;
                expect_refusal("a state cookie that does not match", &r, &[400])?;
                // An expired code (the world's code life; 60 s in production).
                let ttl = cx.gw.report_code_ttl;
                gw_check!(
                    ttl <= Duration::from_secs(5),
                    "the world must give the gateway a short report code life for this case \
                     (GatewayHandle::report_code_ttl, now {ttl:?})"
                );
                let code = handoff_code(&cx, &mut s.jar, &s.host, &state, None).await?;
                tokio::time::sleep(ttl + Duration::from_millis(200)).await;
                let r = redeem(&cx, &code, &state, &state).await?;
                expect_refusal("an expired code", &r, &[400])?;
                Ok(())
            }
        ),
        // ---- X-2: receipts -----------------------------------------------------------------
        case!(
            "a_receipt_token_is_shown_once",
            "A reporter who is not a member gets a receipt token once (at least 128 random \
             bits); it resolves only its own report",
            "gateway.openapi.yaml AppReportReceipt; STEP3 \"System lookups\" (receipt token to \
             report); STEP3 card T-6 \"Done when\" (receipts)",
            ["createAppReport"],
            |cx| {
                let w = &cx.world;
                let t = w.seed_tenant("plaza").await?;
                w.set_public_approval(&t, true).await?;
                let a = w.seed_app(&t, "board", Access::Public).await?;
                let d = w
                    .seed_deployment(
                        &a,
                        Env::Live,
                        &files(&[("index.html", &page("board"))]),
                        None,
                    )
                    .await?;
                w.set_live(&a, &d).await?;
                let host = cx.live_host(&a);
                let mut tokens = Vec::new();
                for title in ["t6 first report", "t6 second report"] {
                    // A new anonymous visitor each time.
                    let mut jar = super::Jar::default();
                    let session = report_session(&cx, &mut jar, &host, None).await?;
                    let r = file_report(&cx, &session, &[("description", title)]).await?;
                    gw_check!(
                        r.status == 201,
                        "createAppReport: expected 201, got {} {}",
                        r.status,
                        r.short_body()
                    );
                    let body = r.json().unwrap_or_default();
                    gw_check!(
                        body.get("issue_id").is_none(),
                        "a reporter who is not a member sees no issue id: {body}"
                    );
                    let token = body["receipt_token"].as_str().unwrap_or("").to_string();
                    cx.secret(&token);
                    // The random part follows the prefix; base64url may hold `_` itself, so
                    // the part after the last `_` is not the random part.
                    let random = token.strip_prefix("ruum_rcpt_").unwrap_or("");
                    gw_check!(
                        random.len() >= 22
                            && random
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
                        "the receipt token must carry at least 22 base64url characters"
                    );
                    tokens.push((token, title));
                }
                gw_check!(tokens[0].0 != tokens[1].0, "two reports got the same token");
                for (token, title) in &tokens {
                    let got = w.resolve_receipt(token).await?;
                    gw_check!(
                        got.as_ref().and_then(|v| v["title"].as_str()) == Some(*title),
                        "a receipt token must resolve its own report, got {got:?}"
                    );
                }
                gw_check!(
                    w.resolve_receipt("ruum_rcpt_t6notatokent6notatokent6")
                        .await?
                        .is_none(),
                    "a made-up token resolved a report"
                );
                Ok(())
            }
        ),
        // ---- B-3: partner keys -------------------------------------------------------------
        case!(
            "a_partner_key_reaches_only_its_api",
            "A partner key reaches only its live app with actor partner and its API and scopes; \
             on a preview, another app or another tenant it is refused and never reaches the app",
            "gateway.openapi.yaml securitySchemes partnerKey; decision 0006-10",
            [],
            |cx| {
                let s = scene(&cx, true).await?;
                let key = cx.world.partner_key(&s.app, "orders").await?;
                cx.secret(key.expose());
                let auth = format!("Bearer {}", key.expose());

                // 1. Live host of its own app: succeeds with verified partner Ruum-User claims.
                let req = Req::get(&s.host, "/api/orders").header("Authorization", &auth);
                let label = req.label();
                let resp = cx.send(req).await?;
                let v = echoed(&label, &resp)?;
                let tokens = echoed_header(&v, "ruum-user");
                gw_check!(
                    tokens.len() == 1,
                    "{label}: expected 1 Ruum-User header, got {}",
                    tokens.len()
                );
                cx.secret(&tokens[0]);
                let claims = verify_user_token(
                    &tokens[0],
                    &cx.gw.user_token_jwks,
                    &Expect::live(&cx.gw.issuer, &s.app.id),
                )
                .map_err(|e| Fail::Failed(format!("{label}: partner Ruum-User failed: {e}")))?;
                gw_check!(
                    claims["actor"] == "partner",
                    "{label}: expected actor partner, got {}",
                    claims["actor"]
                );
                gw_check!(
                    claims["sub"]
                        .as_str()
                        .is_some_and(|sub| sub.starts_with("partner:")),
                    "{label}: expected sub partner:<key-id>"
                );
                gw_check!(
                    claims["api"] == "orders",
                    "{label}: expected api orders, got {}",
                    claims["api"]
                );
                gw_check!(
                    claims["scopes"] == json!(["orders.read"]),
                    "{label}: expected scopes [orders.read], got {}",
                    claims["scopes"]
                );
                gw_check!(
                    claims["roles"] == json!([]),
                    "{label}: partner token must carry no roles, got {}",
                    claims["roles"]
                );
                gw_check!(
                    resp.set_cookies()
                        .iter()
                        .all(|c| !c.starts_with("__Host-ruum")),
                    "{label}: partner request must not set a cookie"
                );

                // 2. Preview host of the same app: refused, never reaches the preview.
                let preview = cx
                    .world
                    .seed_deployment(
                        &s.app,
                        Env::Preview,
                        &files(&[("index.html", &page("p"))]),
                        None,
                    )
                    .await?;
                let preview_echo = Echo::start().await;
                cx.world.set_upstream(&preview, &preview_echo.url).await?;
                let preview_host = cx.preview_host(&s.app, &preview);
                let req = Req::get(&preview_host, "/api/orders").header("Authorization", &auth);
                let label = format!("{} (preview)", req.label());
                let resp = cx.send(req).await?;
                expect_refusal(&label, &resp, &[401, 403])?;
                gw_check!(
                    preview_echo.hits() == 0,
                    "{label}: partner key reached a preview deployment"
                );

                // 3. Another live app of the same tenant: refused, never reaches it.
                let other_app = cx
                    .world
                    .seed_app(&s.tenant, "orchard", Access::Platform)
                    .await?;
                let other_dep = cx
                    .world
                    .seed_deployment(
                        &other_app,
                        Env::Live,
                        &files(&[("index.html", &page("o"))]),
                        None,
                    )
                    .await?;
                cx.world.set_live(&other_app, &other_dep).await?;
                let other_echo = Echo::start().await;
                cx.world.set_upstream(&other_dep, &other_echo.url).await?;
                let other_host = cx.live_host(&other_app);
                let req = Req::get(&other_host, "/api/orders").header("Authorization", &auth);
                let label = format!("{} (other app)", req.label());
                let resp = cx.send(req).await?;
                expect_refusal(&label, &resp, &[401, 403])?;
                gw_check!(
                    other_echo.hits() == 0,
                    "{label}: partner key reached another app"
                );

                // 4. Another tenant's live app: refused, never reaches it.
                let tenant_b = cx.world.seed_tenant("beta").await?;
                let app_b = cx
                    .world
                    .seed_app(&tenant_b, "garden", Access::Platform)
                    .await?;
                let dep_b = cx
                    .world
                    .seed_deployment(
                        &app_b,
                        Env::Live,
                        &files(&[("index.html", &page("b"))]),
                        None,
                    )
                    .await?;
                cx.world.set_live(&app_b, &dep_b).await?;
                let echo_b = Echo::start().await;
                cx.world.set_upstream(&dep_b, &echo_b.url).await?;
                let host_b = cx.live_host(&app_b);
                let req = Req::get(&host_b, "/api/orders").header("Authorization", &auth);
                let label = format!("{} (other tenant)", req.label());
                let resp = cx.send(req).await?;
                expect_refusal(&label, &resp, &[401])?;
                gw_check!(
                    echo_b.hits() == 0,
                    "{label}: partner key reached another tenant's app"
                );
                Ok(())
            }
        ),
        case!(
            "a_partner_key_never_reaches_the_app",
            "Authorization with a partner key, which the gateway authenticated, is removed \
             before the request is forwarded",
            "decision 0006 G point 2; contracts/apps/README.md \"Rules\"",
            [],
            |cx| {
                let s = scene(&cx, true).await?;
                let key = cx.world.partner_key(&s.app, "orders").await?;
                cx.secret(key.expose());
                let req = Req::get(&s.host, "/api/orders")
                    .header("Authorization", &format!("Bearer {}", key.expose()));
                let label = req.label();
                let resp = cx.send(req).await?;
                let v = echoed(&label, &resp)?;
                gw_check!(
                    echoed_header(&v, "authorization").is_empty(),
                    "{label}: the partner key reached the app"
                );
                Ok(())
            }
        ),
        // ---- W-5: custom domains -----------------------------------------------------------
        case!(
            "a_custom_domain_serves_only_when_verified",
            "A custom domain serves its app only when verified (active); a pending domain and a \
             domain of another tenant answer the gateway's 404",
            "decision 0006-16; STEP3 \"Host names and slugs\" and \"System lookups\"",
            [],
            |cx| {
                let w = &cx.world;
                let t = w.seed_tenant("acme").await?;
                let a = w.seed_app(&t, "garden", Access::Platform).await?;
                let d = w
                    .seed_deployment(&a, Env::Live, &files(&[("index.html", &page("g"))]), None)
                    .await?;
                w.set_live(&a, &d).await?;
                let e = Echo::start().await;
                w.set_upstream(&d, &e.url).await?;
                let u = w.seed_user(&t, "mari").await?;
                w.grant(&u, &a, &Relation::View).await?;
                let req = Req::get("garden.t6-unverified.example", "/");
                let label = req.label();
                let resp = cx.send(req).await?;
                expect_refusal(&label, &resp, &[404])?;
                plan(
                    "W-5",
                    "add a custom domain (world step), pending: 404; verified: the sign-in \
                     redirect; another tenant's pending row for the same host: still the \
                     first tenant's",
                )
            }
        ),
    ]
}
