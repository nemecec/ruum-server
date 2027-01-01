//! Card G-3c (backlog T-255): the follow-ups of the internal gateway. The answer of a called app
//! loses its cookies and platform headers; a call has a total deadline and its answer a size
//! cap, both a clear error for the caller with the called app's connection closed; the called
//! app's telemetry row of a call holds its final status (one row per call, written after the
//! answer or the failure); every hop is in the tenant's audit log once (no body, no token), and
//! a hop that cannot be recorded does not happen; `binding-token.schema.json` describes the
//! tokens `issueBindingToken` returns.

use super::support::*;
use ruum_core::NodeId;
use ruum_core::audit::{AuditEntry, AuditLog, AuditQuery, NewAuditEntry};
use ruum_core::authz::Role;
use ruum_core::process::stop_pair;
use ruum_core::telemetry::query::LogQuery;
use ruum_core::telemetry::{
    ATTR_ACTOR, ATTR_CALL, ATTR_STATUS, LogOrigin, StoredLog, StoredValue, TelemetryFilter,
};
use ruum_runtime_api::Cut;
use ruum_runtime_api::limits::Caps;
use ruum_testkit::gateway::token::decode_unverified;
use ruum_testkit::gateway::{Binding, BindingKind, Env, Req, Resp, RuntimeApiWorld};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use uuid::Uuid;

pub(super) fn code(r: &Resp) -> String {
    r.json()
        .and_then(|v| v["error"]["code"].as_str().map(str::to_string))
        .unwrap_or_default()
}

pub(super) fn refused_with(r: &Resp, status: u16, error: &str, what: &str) {
    assert_eq!(r.status, status, "{what}: {}", r.text());
    assert_eq!(code(r), error, "{what}");
}

/// As [`refused_with`], and the error's `hint` is `hint` (the codes are a closed enum; review
/// of G-3c, required change 1).
pub(super) fn refused_with_hint(r: &Resp, status: u16, error: &str, hint: &str, what: &str) {
    refused_with(r, status, error, what);
    let got = r
        .json()
        .and_then(|v| v["error"]["hint"].as_str().map(str::to_string))
        .unwrap_or_default();
    assert_eq!(got, hint, "{what}: {}", r.text());
}

/// The binding `name` to `orchard`'s API `api`, with `delegate`.
pub(super) fn api_binding(name: &str, delegate: bool) -> Binding {
    Binding {
        name: name.into(),
        kind: BindingKind::App {
            app_slug: "orchard".into(),
            api: "api".into(),
            tenant_slug: None,
        },
        on_behalf_of_user: false,
        delegate,
    }
}

/// Reads one request head (the calls of these tests have no body).
pub(super) async fn read_head(s: &mut TcpStream) {
    let mut buf = Vec::new();
    let mut b = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match s.read(&mut b).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&b[..n]),
        }
    }
}

/// An upstream on 127.0.0.1 that runs `serve` for each connection, with the connection's
/// number (from 0). Its URL.
pub(super) async fn upstream<F, Fut>(serve: F) -> String
where
    F: Fn(usize, TcpStream) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let serve = Arc::new(serve);
    tokio::spawn(async move {
        let n = AtomicUsize::new(0);
        while let Ok((s, _)) = l.accept().await {
            let i = n.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(serve(i, s));
        }
    });
    format!("http://{addr}")
}

/// Waits until the peer closed `s` (a read gives end of file or an error), at most `max`.
async fn closed_within(s: &mut TcpStream, max: Duration) -> bool {
    let mut b = [0u8; 256];
    let end = Instant::now() + max;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        match tokio::time::timeout(left, s.read(&mut b)).await {
            Ok(Ok(0)) | Ok(Err(_)) => return true,
            Ok(Ok(_)) => continue,
            Err(_) => return false,
        }
    }
}

/// The calling app `garden` with the API bindings `orders` and `delegated_orders` to `orchard`.
async fn apps(w: &World, upstream_url: &str) -> (AppSeed, AppSeed) {
    let b = w.seed_app("acme", "orchard", &[]).await.unwrap();
    w.set_upstream(&b, upstream_url).await.unwrap();
    let a = w
        .seed_app(
            "acme",
            "garden",
            &[
                api_binding("orders", false),
                api_binding("delegated_orders", true),
            ],
        )
        .await
        .unwrap();
    (w.seed(&a).unwrap(), w.seed(&b).unwrap())
}

/// The statuses of the called app's telemetry rows of calls by `caller`, sorted (`None`: a row
/// without a status, as the app gateway's).
pub(super) async fn call_rows(w: &World, called: &AppSeed, caller: &AppSeed) -> Vec<Option<i64>> {
    let logs = w
        .state
        .services
        .telemetry
        .search_logs(
            &w.state.services,
            &World::ctx(called.tenant, called.owner),
            called.app,
            LogQuery::default(),
        )
        .await
        .unwrap();
    let mut rows = logs
        .items
        .iter()
        .filter(|l| {
            l.origin == LogOrigin::Platform
                && l.fields.get(ATTR_ACTOR)
                    == Some(&StoredValue::Text(format!("app:{}", caller.app.0)))
        })
        .map(|l| match l.fields.get(ATTR_STATUS) {
            Some(StoredValue::Int(s)) => Some(*s),
            None => None,
            other => panic!("ruum.status is not a number: {other:?}"),
        })
        .collect::<Vec<_>>();
    rows.sort();
    rows
}

/// The call IDs (`ruum.call`) of the called app's telemetry rows of calls by `caller`, sorted
/// (card G-3d; `None`: a row without one). Read from the store, as an operator does: no answer to
/// an editor of the app holds one (card PRIV-1, finding PV-7).
async fn call_ids(w: &World, called: &AppSeed, caller: &AppSeed) -> Vec<Option<String>> {
    let shown = w
        .state
        .services
        .telemetry
        .search_logs(
            &w.state.services,
            &World::ctx(called.tenant, called.owner),
            called.app,
            LogQuery::default(),
        )
        .await
        .unwrap();
    assert!(
        shown
            .items
            .iter()
            .all(|l| !l.fields.contains_key(ATTR_CALL))
    );
    let stored = w
        .state
        .services
        .telemetry
        .store()
        .read(called.tenant, &TelemetryFilter::app(called.app))
        .await
        .unwrap();
    let field = |l: &StoredLog, key: &str| {
        let found = l.fields.iter().find(|a| a.key == key);
        found.map(|a| a.value.clone())
    };
    let mut ids = stored
        .logs
        .iter()
        .filter(|l| {
            field(l, ATTR_ACTOR) == Some(StoredValue::Text(format!("app:{}", caller.app.0)))
        })
        .map(|l| match field(l, ATTR_CALL) {
            Some(StoredValue::Text(s)) => Some(s),
            None => None,
            other => panic!("ruum.call is not text: {other:?}"),
        })
        .collect::<Vec<_>>();
    ids.sort();
    ids
}

/// The call IDs (`data.call`) of audit records, sorted.
fn audit_calls(all: &[AuditEntry]) -> Vec<Option<String>> {
    let mut ids = all
        .iter()
        .map(|e| e.data["call"].as_str().map(str::to_string))
        .collect::<Vec<_>>();
    ids.sort();
    ids
}

/// The audit records of app-to-app hops in the tenant of `seed`, newest first. `actor`: only
/// those of this principal (the caller's view).
pub(super) async fn hops(w: &World, seed: &AppSeed, actor: Option<Uuid>) -> Vec<AuditEntry> {
    w.state
        .services
        .audit
        .list(
            &World::ctx(seed.tenant, seed.owner),
            AuditQuery {
                actor,
                action: Some("app.api_call".into()),
                ..AuditQuery::default()
            },
        )
        .await
        .unwrap()
        .items
}

/// The view of the called app: the records whose target is the app.
pub(super) fn targeting(all: &[AuditEntry], app: NodeId) -> Vec<&AuditEntry> {
    all.iter()
        .filter(|e| e.target_type.as_deref() == Some("app") && e.target_id == Some(app.to_string()))
        .collect()
}

/// A record holds no token, body or header of the call.
fn no_secrets(e: &AuditEntry, secrets: &[&str]) {
    let text = serde_json::to_string(e).unwrap();
    for s in secrets {
        assert!(!text.contains(s), "the audit record holds a secret: {text}");
    }
    for word in [
        "Bearer",
        "authorization",
        "cookie",
        "body",
        "ticket",
        "user_token",
    ] {
        assert!(
            !text.contains(word),
            "the audit record names {word}: {text}"
        );
    }
}

/// Card G-3c, items 2 to 4: the caller gets the called app's status, body and own headers,
/// never its `Set-Cookie` or `ruum-*`/`ruum_*` headers. The called app's telemetry has one row
/// per call with the final status, and the tenant's audit log one record per hop, seen from
/// the caller (actor) and from the called app (target). A refused call writes neither.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn internal_gateway_answers_lose_cookies_and_platform_headers_and_record_each_call() {
    let url = upstream(|_, mut s| async move {
        read_head(&mut s).await;
        let _ = s
            .write_all(
                b"HTTP/1.1 201 Created\r\nContent-Length: 5\r\nContent-Type: text/plain\r\n\
                  Set-Cookie: session=abc; Path=/\r\nSet-Cookie: other=1\r\n\
                  Ruum-User: forged-by-the-called-app\r\nRuum-Request-Id: x\r\nruum_x: y\r\n\
                  X-App: kept\r\nConnection: close\r\n\r\nhello",
            )
            .await;
    })
    .await;
    let w = World::new().await.unwrap();
    let (sa, sb) = apps(&w, &url).await;
    let wt = w.token_for(&sa, sa.live, Env::Live);
    let host = format!("orders.api.{INTERNAL_HOST}");
    let call = || Req::get(&host, "/orders").header("Authorization", &format!("Bearer {wt}"));

    let r = w.send(call()).await.unwrap();
    assert_eq!(r.status, 201, "{}", r.text());
    assert_eq!(r.text(), "hello");
    assert_eq!(r.header("x-app"), Some("kept"));
    assert_eq!(r.header("content-type"), Some("text/plain"));
    for gone in ["set-cookie", "ruum-user", "ruum-request-id", "ruum_x"] {
        assert!(r.headers_all(gone).is_empty(), "{gone} reached the caller");
    }
    assert!(r.set_cookies().is_empty());
    assert_eq!(call_rows(&w, &sb, &sa).await, vec![Some(201)]);

    // The caller's view (actor) and the called app's view (target) show the one hop.
    let mine = hops(&w, &sa, Some(sa.app.0)).await;
    assert_eq!(mine.len(), 1, "{mine:?}");
    let e = &mine[0];
    assert_eq!(e.actor.actor.kind, ruum_core::actor::PrincipalKind::App);
    assert_eq!(e.actor.actor.id.0, sa.app.0);
    assert_eq!(e.actor.on_behalf_of, None);
    assert_eq!(targeting(&mine, sb.app).len(), 1);
    assert_eq!(e.data["via"], "internal_gateway");
    assert_eq!(e.data["api"], "api");
    assert_eq!(e.data["caller_app"], sa.app.0.to_string());
    assert_eq!(e.data["caller_environment"], "live");
    assert!(
        e.data["call"]
            .as_str()
            .is_some_and(|c| Uuid::parse_str(c).is_ok())
    );
    no_secrets(e, &[&wt, "hello", "session=abc"]);
    let all = hops(&w, &sb, None).await;
    assert_eq!(targeting(&all, sb.app).len(), 1);
    // The row and the record name the same call (card G-3d, backlog T-267 item 3).
    assert_eq!(
        call_ids(&w, &sb, &sa).await,
        vec![e.data["call"].as_str().map(str::to_string)]
    );

    // One more call: one more row and one more record.
    assert_eq!(w.send(call()).await.unwrap().status, 201);
    assert_eq!(call_rows(&w, &sb, &sa).await, vec![Some(201), Some(201)]);
    assert_eq!(targeting(&hops(&w, &sb, None).await, sb.app).len(), 2);
    assert_eq!(hops(&w, &sa, Some(sa.app.0)).await.len(), 2);
    let ids = call_ids(&w, &sb, &sa).await;
    assert_eq!(ids, audit_calls(&hops(&w, &sa, Some(sa.app.0)).await));
    assert_ne!(ids[0], ids[1], "two calls share an ID");

    // A refused call (no such binding) writes no row and no record.
    let r = w
        .send(
            Req::get(&format!("ghost.api.{INTERNAL_HOST}"), "/orders")
                .header("Authorization", &format!("Bearer {wt}")),
        )
        .await
        .unwrap();
    refused_with(&r, 403, "permission_denied", "an unknown binding");
    assert_eq!(call_rows(&w, &sb, &sa).await.len(), 2);
    assert_eq!(hops(&w, &sa, Some(sa.app.0)).await.len(), 2);
}

/// Card G-3c, item 1: an answer over the size cap is `502 unavailable`, hint
/// `response_too_large`, for the caller, and the called app's connection is closed, for a
/// streamed answer and for one whose `Content-Length` is over the cap. The telemetry row has the status `502`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_over_the_size_cap_is_refused_and_its_connection_closed() {
    let (closed_tx, mut closed_rx) = tokio::sync::mpsc::unbounded_channel::<(usize, bool)>();
    let url = upstream(move |i, mut s| {
        let closed = closed_tx.clone();
        async move {
            read_head(&mut s).await;
            if i == 0 {
                // A streamed answer without end: the writes fail once the gateway closes.
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
                    .await;
                let chunk = format!("400\r\n{}\r\n", "x".repeat(1024));
                let end = Instant::now() + Duration::from_secs(15);
                let mut gone = false;
                while Instant::now() < end {
                    if s.write_all(chunk.as_bytes()).await.is_err() {
                        gone = true;
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                let _ = closed.send((i, gone));
            } else {
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\n\r\nxx")
                    .await;
                let gone = closed_within(&mut s, Duration::from_secs(10)).await;
                let _ = closed.send((i, gone));
            }
        }
    })
    .await;
    let w = World::with(Opts {
        caps: Some(Caps {
            call_response_bytes: 4096,
            ..Caps::default()
        }),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (sa, sb) = apps(&w, &url).await;
    let wt = w.token_for(&sa, sa.live, Env::Live);
    let host = format!("orders.api.{INTERNAL_HOST}");
    for round in 0..2 {
        let started = Instant::now();
        let r = w
            .send(Req::get(&host, "/big").header("Authorization", &format!("Bearer {wt}")))
            .await
            .unwrap();
        refused_with_hint(
            &r,
            502,
            "unavailable",
            "response_too_large",
            "an answer over the cap",
        );
        assert!(r.text().contains("4096"), "{}", r.text());
        assert!(started.elapsed() < Duration::from_secs(10));
        let (i, gone) = tokio::time::timeout(Duration::from_secs(20), closed_rx.recv())
            .await
            .expect("the upstream reports")
            .unwrap();
        assert_eq!(i, round);
        assert!(
            gone,
            "round {round}: the called app's connection stayed open"
        );
    }
    assert_eq!(call_rows(&w, &sb, &sa).await, vec![Some(502), Some(502)]);
}

/// Card G-3c, item 1: a call past its total deadline is `504 unavailable`, hint
/// `upstream_timeout`, for the caller, whether the called app sends nothing or stops in the
/// middle of its body, and the called app's connection is closed. The telemetry row has the status `504`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_past_its_deadline_is_refused_and_its_connection_closed() {
    let (closed_tx, mut closed_rx) = tokio::sync::mpsc::unbounded_channel::<(usize, bool)>();
    let url = upstream(move |i, mut s| {
        let closed = closed_tx.clone();
        async move {
            read_head(&mut s).await;
            if i == 1 {
                // The head and a part of the body, then nothing: the deadline covers the body.
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nab")
                    .await;
            }
            let gone = closed_within(&mut s, Duration::from_secs(15)).await;
            let _ = closed.send((i, gone));
        }
    })
    .await;
    let w = World::with(Opts {
        caps: Some(Caps {
            call_deadline: Duration::from_millis(800),
            ..Caps::default()
        }),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (sa, sb) = apps(&w, &url).await;
    let wt = w.token_for(&sa, sa.live, Env::Live);
    let host = format!("orders.api.{INTERNAL_HOST}");
    for round in 0..2 {
        let started = Instant::now();
        let r = w
            .send(Req::get(&host, "/slow").header("Authorization", &format!("Bearer {wt}")))
            .await
            .unwrap();
        refused_with_hint(
            &r,
            504,
            "unavailable",
            "upstream_timeout",
            "a call past its deadline",
        );
        let took = started.elapsed();
        assert!(
            took >= Duration::from_millis(700) && took < Duration::from_secs(8),
            "round {round}: {took:?}"
        );
        let (i, gone) = tokio::time::timeout(Duration::from_secs(20), closed_rx.recv())
            .await
            .expect("the upstream reports")
            .unwrap();
        assert_eq!(i, round);
        assert!(
            gone,
            "round {round}: the called app's connection stayed open"
        );
    }
    assert_eq!(call_rows(&w, &sb, &sa).await, vec![Some(504), Some(504)]);
}

/// Review of G-3c, required change 2: a caller that closes its connection while the called app
/// works still gets its call recorded. The called app gets the request and answers; the call
/// runs to its end without the caller, and its one telemetry row is written with the called
/// app's status. Without this, sandbox code could make every call unmetered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_caller_that_goes_away_mid_call_still_has_its_call_recorded() {
    let (head_tx, mut head_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let (answered_tx, mut answered_rx) = tokio::sync::mpsc::unbounded_channel::<bool>();
    let url = upstream(move |_, mut s| {
        let head = head_tx.clone();
        let answered = answered_tx.clone();
        async move {
            read_head(&mut s).await;
            let _ = head.send(());
            // The called app works on the request; the caller goes away meanwhile.
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let sent = s
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await
                .is_ok();
            let _ = answered.send(sent);
        }
    })
    .await;
    let w = World::new().await.unwrap();
    let (sa, sb) = apps(&w, &url).await;
    let wt = w.token_for(&sa, sa.live, Env::Live);

    // From the caller's own sandbox (the caller network gate of RT-GATE).
    let mut c = w.connect_as(&wt).await;
    let head = format!(
        "GET /orders HTTP/1.1\r\nHost: orders.api.{INTERNAL_HOST}\r\n\
         Authorization: Bearer {wt}\r\n\r\n"
    );
    c.write_all(head.as_bytes()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), head_rx.recv())
        .await
        .expect("the called app gets the request")
        .unwrap();
    // The caller closes its socket before the answer.
    drop(c);

    let sent = tokio::time::timeout(Duration::from_secs(10), answered_rx.recv())
        .await
        .expect("the called app answers")
        .unwrap();
    assert!(sent, "the gateway closed the called app's connection");
    let end = Instant::now() + Duration::from_secs(10);
    let mut rows = call_rows(&w, &sb, &sa).await;
    while rows.is_empty() && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(100)).await;
        rows = call_rows(&w, &sb, &sa).await;
    }
    assert_eq!(rows, vec![Some(200)], "the call is recorded once");
    assert_eq!(hops(&w, &sa, Some(sa.app.0)).await.len(), 1);
}

/// The stop of the process waits for a call whose caller went away: no connection is open, the
/// called app still works, and the call's row is there before the process ends. At most for the
/// time of the stop: a longer call is cut and counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_waits_for_a_call_without_its_caller() {
    for (limit, cut) in [
        (Duration::from_secs(10), Cut::default()),
        (
            Duration::from_millis(300),
            Cut {
                connections: 0,
                calls: 1,
            },
        ),
    ] {
        let (head_tx, mut head_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let url = upstream(move |_, mut s| {
            let head = head_tx.clone();
            async move {
                read_head(&mut s).await;
                let _ = head.send(());
                tokio::time::sleep(Duration::from_millis(1500)).await;
                let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
                let _ = s.write_all(answer).await;
            }
        })
        .await;
        let mut w = World::new().await.unwrap();
        let (sa, sb) = apps(&w, &url).await;
        let wt = w.token_for(&sa, sa.live, Env::Live);
        let (stop, stopped) = stop_pair();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        w.runtime = l.local_addr().unwrap();
        let rt = w.rt.clone();
        let server = tokio::spawn(ruum_runtime_api::serve_until(l, rt, stopped, limit));

        let mut c = w.connect_as(&wt).await;
        let head = format!(
            "GET /orders HTTP/1.1\r\nHost: orders.api.{INTERNAL_HOST}\r\n\
             Authorization: Bearer {wt}\r\n\r\n"
        );
        c.write_all(head.as_bytes()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), head_rx.recv())
            .await
            .expect("the called app gets the request")
            .unwrap();
        drop(c);
        stop.stop();
        assert_eq!(server.await.unwrap().unwrap(), cut);
        let want = if cut.calls == 0 {
            vec![Some(200)]
        } else {
            vec![]
        };
        assert_eq!(call_rows(&w, &sb, &sa).await, want);
    }
}

/// Card G-3c, item 3: the ticket of a call writes one row, for its own caller, with an HTTP
/// status, once. Another app with its own valid token, a status that is not an HTTP status, a
/// changed ticket and a second use are refused and write nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_ticket_writes_one_row_for_its_own_caller_once() {
    let echo = ruum_testkit::gateway::Echo::start().await;
    let w = World::new().await.unwrap();
    let (sa, sb) = apps(&w, &echo.url).await;
    let wt = w.token_for(&sa, sa.live, Env::Live);
    let caller = json!({
        "tenant_id": sa.tenant,
        "app_id": sa.app,
        "principal": sa.app.0,
        "deployment_id": sa.live,
        "environment": "live",
    });
    let (status, body) = w
        .core_route(
            "/call",
            Some(&wt),
            &json!({ "caller": caller, "binding": "orders", "api": "api", "status_after": true }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let answer: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(answer["state"], "allowed", "{body}");
    let ticket = answer["ticket"].as_str().expect("a ticket").to_string();
    // The ticket is not a credential of the runtime API.
    let r = w.get("/v1/self", &ticket).await.unwrap();
    assert_eq!(r.status, 401, "{}", r.text());
    let (_, claims) = decode_unverified(&ticket).unwrap();
    assert_eq!(claims["typ"], "app_call_ticket");
    assert_eq!(claims["aud"], "ruum.core");

    let done = |token: &str, caller: &Value, ticket: &str, status: u16| {
        let body = json!({ "caller": caller, "ticket": ticket, "status": status });
        let token = token.to_string();
        let w = &w;
        async move { w.core_route("/call-done", Some(&token), &body).await }
    };
    let state = |r: (u16, String)| -> String {
        assert_eq!(r.0, 200, "{}", r.1);
        serde_json::from_str::<Value>(&r.1).unwrap()["state"]
            .as_str()
            .unwrap()
            .to_string()
    };

    // The called app itself, with its own valid token, cannot use the caller's ticket.
    let ot = w.token_for(&sb, sb.live, Env::Live);
    let orchard = json!({
        "tenant_id": sb.tenant,
        "app_id": sb.app,
        "principal": sb.app.0,
        "deployment_id": sb.live,
        "environment": "live",
    });
    assert_eq!(state(done(&ot, &orchard, &ticket, 200).await), "refused");
    // The caller's body cannot name another caller than its token.
    assert_eq!(done(&wt, &orchard, &ticket, 200).await.0, 401);
    // Not an HTTP status.
    assert_eq!(state(done(&wt, &caller, &ticket, 42).await), "refused");
    assert_eq!(state(done(&wt, &caller, &ticket, 600).await), "refused");
    // A changed ticket (one character of the payload, under the same signature).
    let mut parts: Vec<String> = ticket.split('.').map(str::to_string).collect();
    let mid = parts[1].len() / 2;
    let flipped = if &parts[1][mid..=mid] == "A" {
        "B"
    } else {
        "A"
    };
    parts[1].replace_range(mid..=mid, flipped);
    assert_eq!(
        state(done(&wt, &caller, &parts.join("."), 200).await),
        "refused"
    );
    assert!(call_rows(&w, &sb, &sa).await.is_empty());

    // The caller's own ticket writes its row once.
    assert_eq!(state(done(&wt, &caller, &ticket, 418).await), "recorded");
    assert_eq!(state(done(&wt, &caller, &ticket, 200).await), "refused");
    assert_eq!(call_rows(&w, &sb, &sa).await, vec![Some(418)]);
    assert_eq!(echo.hits(), 0, "the core routes never call the called app");
}

/// Card G-3c, item 4: a delegated hop records the user it acts for and the chain; the app
/// gateway's hop (an `app_binding` token) is recorded too, once per call and not per WebSocket
/// recheck; its telemetry row has no status (the app gateway sends none back).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delegated_and_app_gateway_hops_are_recorded_once() {
    use ruum_core::identity::app_sign_in::wire::AppBindingAnswer;
    let echo = ruum_testkit::gateway::Echo::start().await;
    let w = World::new().await.unwrap();
    let (sa, sb) = apps(&w, &echo.url).await;
    let wt = w.token_for(&sa, sa.live, Env::Live);
    let guest = w.person("g3c").await.unwrap();
    w.state
        .services
        .tenants
        .add_guest_from_email_grant(sa.tenant, guest, json!({ "via": "g3c" }))
        .await
        .unwrap();
    w.grant(guest, sa.app, Role::Edit).await.unwrap();
    w.grant(guest, sb.app, Role::View).await.unwrap();
    let ut = w
        .user_token_of(&sa, Env::Live, guest, "user")
        .await
        .unwrap();
    let ex = w.exchange(&wt, ut.expose()).await.unwrap();
    assert_eq!(ex.status, 200, "{}", ex.text());
    let dt = ex.json().unwrap()["access_token"]
        .as_str()
        .unwrap()
        .to_string();
    let r = w
        .send(
            Req::get(&format!("delegated-orders.api.{INTERNAL_HOST}"), "/items")
                .header("Authorization", &format!("Bearer {dt}")),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200, "{}", r.text());
    let mine = hops(&w, &sa, Some(sa.app.0)).await;
    assert_eq!(mine.len(), 1, "{mine:?}");
    assert_eq!(mine[0].actor.on_behalf_of, Some(guest));
    assert_eq!(mine[0].data["chain"], json!([format!("app:{}", sa.app.0)]));
    assert_eq!(targeting(&mine, sb.app).len(), 1);
    no_secrets(&mine[0], &[&wt, &dt, ut.expose()]);

    // The app gateway's hop: an `app_binding` token, checked as the app gateway checks it.
    let r = w
        .send(
            Req::post(INTERNAL_HOST, "/v1/bindings/orders/token")
                .header("Authorization", &format!("Bearer {wt}")),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200, "{}", r.text());
    let bt = r.json().unwrap()["access_token"]
        .as_str()
        .unwrap()
        .to_string();
    let svc = ruum_core::apps::runtime_api::RuntimeApiService::new(&w.state.services);
    let a = svc
        .verify_gateway_binding_token(sb.tenant, sb.app, &bt, false)
        .await
        .unwrap();
    assert!(matches!(a, AppBindingAnswer::Allowed(_)), "{a:?}");
    for _ in 0..2 {
        let a = svc
            .verify_gateway_binding_token(sb.tenant, sb.app, &bt, true)
            .await
            .unwrap();
        assert!(matches!(a, AppBindingAnswer::Allowed(_)), "{a:?}");
    }
    let mine = hops(&w, &sa, Some(sa.app.0)).await;
    assert_eq!(mine.len(), 2, "{mine:?}");
    let gw = &mine[0];
    assert_eq!(gw.data["via"], "gateway");
    assert_eq!(gw.actor.on_behalf_of, None);
    assert!(gw.data.get("call").is_none());
    no_secrets(gw, &[&wt, &bt]);
    assert_eq!(targeting(&hops(&w, &sb, None).await, sb.app).len(), 2);
    // The delegated call's row has its status; the app gateway's has none.
    assert_eq!(call_rows(&w, &sb, &sa).await, vec![None, Some(200)]);
}

/// An audit log that refuses the records of app-to-app hops and keeps every other entry.
struct NoHopRecords(Arc<dyn AuditLog>);

#[async_trait::async_trait]
impl AuditLog for NoHopRecords {
    async fn record(
        &self,
        ctx: &ruum_core::actor::Context,
        entry: NewAuditEntry,
    ) -> ruum_core::error::Result<()> {
        if entry.action == "app.api_call" {
            return Err(ruum_core::Error::Internal("the audit store is down".into()));
        }
        self.0.record(ctx, entry).await
    }
    async fn record_first_use(
        &self,
        ctx: &ruum_core::actor::Context,
        session: Uuid,
        entry: NewAuditEntry,
    ) -> ruum_core::error::Result<bool> {
        self.0.record_first_use(ctx, session, entry).await
    }
    async fn list(
        &self,
        ctx: &ruum_core::actor::Context,
        query: AuditQuery,
    ) -> ruum_core::error::Result<ruum_core::paging::Page<AuditEntry>> {
        self.0.list(ctx, query).await
    }
}

/// Card G-3c, item 4: a hop that cannot be recorded does not happen: the caller gets `503`,
/// the called app no request, and no row is written. The same world without the failure is
/// the control.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hop_that_cannot_be_recorded_does_not_happen() {
    let echo = ruum_testkit::gateway::Echo::start().await;
    let w = World::with_services(
        Opts::default(),
        Some(Arc::new(|s: &mut ruum_core::Services| {
            s.audit = Arc::new(NoHopRecords(s.audit.clone()));
        })),
    )
    .await
    .unwrap();
    let (sa, sb) = apps(&w, &echo.url).await;
    let wt = w.token_for(&sa, sa.live, Env::Live);
    let r = w
        .send(
            Req::get(&format!("orders.api.{INTERNAL_HOST}"), "/items")
                .header("Authorization", &format!("Bearer {wt}")),
        )
        .await
        .unwrap();
    refused_with(&r, 503, "unavailable", "an unrecorded hop");
    assert_eq!(echo.hits(), 0, "the called app got an unrecorded call");
    assert!(call_rows(&w, &sb, &sa).await.is_empty());

    let control = World::new().await.unwrap();
    let echo2 = ruum_testkit::gateway::Echo::start().await;
    let (ca, _) = apps(&control, &echo2.url).await;
    let ct = control.token_for(&ca, ca.live, Env::Live);
    let r = control
        .send(
            Req::get(&format!("orders.api.{INTERNAL_HOST}"), "/items")
                .header("Authorization", &format!("Bearer {ct}")),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(echo2.hits(), 1);
}

/// A meter that fails while `down` is set (a world whose telemetry rows cannot be written).
struct SwitchedMeter {
    down: Arc<std::sync::atomic::AtomicBool>,
    inner: ruum_core::usage::MemoryUsageSink,
}

#[async_trait::async_trait]
impl ruum_core::usage::UsageSink for SwitchedMeter {
    async fn record(&self, event: ruum_core::usage::UsageEvent) -> ruum_core::error::Result<()> {
        if self.down.load(Ordering::SeqCst) {
            return Err(ruum_core::Error::Internal("metering is down".into()));
        }
        self.inner.record(event).await
    }
}

/// Telemetry of `s` whose meter fails while `down` is set.
fn switched_telemetry(
    s: &ruum_core::Services,
    down: &Arc<std::sync::atomic::AtomicBool>,
) -> Arc<ruum_core::telemetry::query::TelemetryService> {
    Arc::new(ruum_core::telemetry::query::TelemetryService::memory(
        (*s.tenant_keys).clone(),
        Arc::new(SwitchedMeter {
            down: down.clone(),
            inner: ruum_core::usage::MemoryUsageSink::new(),
        }),
        None,
    ))
}

/// Review of G-3c, finding 1, and its re-check, finding 1: a ticket's claim is in the shared
/// idempotency store, so another core process (or the same one after a restart) refuses a used
/// ticket. A failed write keeps the claim: the meter or the store may have taken the row before
/// the error, so no process writes it again (no call is counted twice).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_ticket_is_used_once_across_core_processes_even_when_its_write_failed() {
    use ruum_core::apps::runtime_api::RuntimeApiService;
    use ruum_core::apps::runtime_api::wire::{ApiCallDone, ApiCallDoneAnswer};
    let echo = ruum_testkit::gateway::Echo::start().await;
    let w = World::new().await.unwrap();
    let (sa, sb) = apps(&w, &echo.url).await;
    let wt = w.token_for(&sa, sa.live, Env::Live);
    let caller = json!({
        "tenant_id": sa.tenant,
        "app_id": sa.app,
        "principal": sa.app.0,
        "deployment_id": sa.live,
        "environment": "live",
    });
    let ticket_of = || async {
        let (status, body) = w
            .core_route(
                "/call",
                Some(&wt),
                &json!({ "caller": caller, "binding": "orders", "api": "api", "status_after": true }),
            )
            .await;
        assert_eq!(status, 200, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["ticket"]
            .as_str()
            .expect("a ticket")
            .to_string()
    };
    let done_of = |ticket: &str, status: u16| -> ApiCallDone {
        serde_json::from_value(json!({ "caller": caller, "ticket": ticket, "status": status }))
            .unwrap()
    };

    // One core process writes the row; another process, the listener's own and a restarted
    // one refuse the ticket.
    let ticket = ticket_of().await;
    let done = done_of(&ticket, 201);
    assert_eq!(
        RuntimeApiService::new(&w.state.services)
            .call_done(&done)
            .await
            .unwrap(),
        ApiCallDoneAnswer::Recorded
    );
    assert_eq!(
        RuntimeApiService::new(&w.state.services)
            .call_done(&done)
            .await
            .unwrap(),
        ApiCallDoneAnswer::Refused
    );
    let (status, body) = w
        .core_route(
            "/call-done",
            Some(&wt),
            &json!({ "caller": caller, "ticket": ticket, "status": 200 }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("refused"), "{body}");
    assert_eq!(call_rows(&w, &sb, &sa).await, vec![Some(201)]);

    // A second call: a core process whose meter is down fails the write; the retry in another
    // process is refused, and so is the first process once its meter is back.
    let done = done_of(&ticket_of().await, 202);
    let down = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut broken = w.state.services.clone();
    broken.telemetry = switched_telemetry(&broken, &down);
    assert!(
        RuntimeApiService::new(&broken)
            .call_done(&done)
            .await
            .is_err()
    );
    assert_eq!(
        RuntimeApiService::new(&w.state.services)
            .call_done(&done)
            .await
            .unwrap(),
        ApiCallDoneAnswer::Refused
    );
    down.store(false, Ordering::SeqCst);
    assert_eq!(
        RuntimeApiService::new(&broken)
            .call_done(&done)
            .await
            .unwrap(),
        ApiCallDoneAnswer::Refused
    );
    assert_eq!(call_rows(&w, &sb, &sa).await, vec![Some(201)]);
}

/// Review of G-3c, finding 3 (rolling deploy): a runtime API of the earlier release sends no
/// `status_after`; the core then writes the row before the call, without a status, and gives
/// no ticket, as before G-3c. The hop is in the audit log either way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_earlier_runtime_api_gets_its_row_before_the_call() {
    let echo = ruum_testkit::gateway::Echo::start().await;
    let w = World::new().await.unwrap();
    let (sa, sb) = apps(&w, &echo.url).await;
    let wt = w.token_for(&sa, sa.live, Env::Live);
    let caller = json!({
        "tenant_id": sa.tenant,
        "app_id": sa.app,
        "principal": sa.app.0,
        "deployment_id": sa.live,
        "environment": "live",
    });
    let (status, body) = w
        .core_route(
            "/call",
            Some(&wt),
            &json!({ "caller": caller, "binding": "orders", "api": "api" }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let answer: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(answer["state"], "allowed", "{body}");
    assert!(answer.get("ticket").is_none(), "{body}");
    assert_eq!(call_rows(&w, &sb, &sa).await, vec![None]);
    assert_eq!(hops(&w, &sa, Some(sa.app.0)).await.len(), 1);
    // The row before the call also names the call of the hop's record (card G-3d).
    assert_eq!(
        call_ids(&w, &sb, &sa).await,
        audit_calls(&hops(&w, &sa, Some(sa.app.0)).await)
    );

    // A runtime API with the setting off (`RUUM_RUNTIME_CALL_STATUS_AFTER=false`, while cores
    // of the earlier release may run; the default until card G-3d; Kimi re-check of G-3c,
    // finding 3): a whole call through it has the row before the call, and the caller gets the
    // called app's answer.
    let mut off = ruum_runtime_api::Config::new(ISSUER, INTERNAL_HOST);
    off.call_status_after = false;
    let other = w.second_runtime_with(off).await.unwrap();
    // From the caller's own sandbox (the caller network gate of RT-GATE).
    let r = ruum_testkit::gateway::http::send_from(
        other,
        w.source_for(&wt).expect("the caller's sandbox"),
        &Req::get(&format!("orders.api.{INTERNAL_HOST}"), "/orders")
            .header("Authorization", &format!("Bearer {wt}")),
        Duration::from_secs(20),
    )
    .await
    .unwrap();
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(echo.hits(), 1);
    assert_eq!(call_rows(&w, &sb, &sa).await, vec![None, None]);
    assert_eq!(hops(&w, &sa, Some(sa.app.0)).await.len(), 2);

    // A runtime API with the default settings (card G-3d, backlog T-264): the status row,
    // written after the call.
    let default = w.second_runtime().await.unwrap();
    let r = ruum_testkit::gateway::http::send_from(
        default,
        w.source_for(&wt).expect("the caller's sandbox"),
        &Req::get(&format!("orders.api.{INTERNAL_HOST}"), "/orders")
            .header("Authorization", &format!("Bearer {wt}")),
        Duration::from_secs(20),
    )
    .await
    .unwrap();
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(echo.hits(), 2);
    assert_eq!(call_rows(&w, &sb, &sa).await, vec![None, None, Some(200)]);
    assert_eq!(hops(&w, &sa, Some(sa.app.0)).await.len(), 3);
}

/// Card G-3d (backlog T-267 item 2; review of G-3c, note 6): the answer to a `HEAD` call keeps
/// the called app's `Content-Length`, not the length of the empty body the gateway holds; a
/// `GET` answer still gets the length of its body.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_head_answer_keeps_the_called_apps_length() {
    let url = upstream(|_, mut s| async move {
        let mut buf = Vec::new();
        let mut b = [0u8; 1024];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            match s.read(&mut b).await {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&b[..n]),
            }
        }
        let answer: &[u8] = if buf.starts_with(b"HEAD ") {
            b"HTTP/1.1 200 OK\r\nContent-Length: 1234\r\nContent-Type: text/plain\r\n\
              Connection: close\r\n\r\n"
        } else {
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello"
        };
        let _ = s.write_all(answer).await;
    })
    .await;
    let w = World::new().await.unwrap();
    let (sa, sb) = apps(&w, &url).await;
    let wt = w.token_for(&sa, sa.live, Env::Live);
    let host = format!("orders.api.{INTERNAL_HOST}");
    let r = w
        .send(Req::new("HEAD", &host, "/orders").header("Authorization", &format!("Bearer {wt}")))
        .await
        .unwrap();
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("content-length"), Some("1234"));
    assert_eq!(r.header("content-type"), Some("text/plain"));
    assert!(r.text().is_empty());
    let r = w
        .send(Req::get(&host, "/orders").header("Authorization", &format!("Bearer {wt}")))
        .await
        .unwrap();
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("content-length"), Some("5"));
    assert_eq!(r.text(), "hello");
    assert_eq!(call_rows(&w, &sb, &sa).await, vec![Some(200), Some(200)]);
}

/// Review of G-3c, finding 2: when the call's row cannot be written, the caller gets `503`
/// in place of the called app's answer (fail closed); with the meter back, calls pass again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_whose_row_cannot_be_written_is_not_answered() {
    let echo = ruum_testkit::gateway::Echo::start().await;
    let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let switch = down.clone();
    let w = World::with_services(
        Opts::default(),
        Some(Arc::new(move |s: &mut ruum_core::Services| {
            s.telemetry = switched_telemetry(s, &switch);
        })),
    )
    .await
    .unwrap();
    let (sa, sb) = apps(&w, &echo.url).await;
    let wt = w.token_for(&sa, sa.live, Env::Live);
    let host = format!("orders.api.{INTERNAL_HOST}");
    let call =
        || w.send(Req::get(&host, "/orders").header("Authorization", &format!("Bearer {wt}")));
    down.store(true, Ordering::SeqCst);
    let r = call().await.unwrap();
    refused_with(&r, 503, "unavailable", "a call without its row");
    assert!(r.text().contains("could not record"), "{}", r.text());
    assert_eq!(echo.hits(), 1, "the called app answered");
    assert!(call_rows(&w, &sb, &sa).await.is_empty());
    // Control: with the meter back, the call passes and has its row.
    down.store(false, Ordering::SeqCst);
    let r = call().await.unwrap();
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(call_rows(&w, &sb, &sa).await, vec![Some(200)]);
}

/// Review of G-3c, finding 4: the bodies a call holds count against the tenant's budget of
/// held bytes. An answer or a request over it is `503 unavailable` with `Retry-After`, the
/// called app's connection is closed, and every held byte is given back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn call_bodies_over_the_held_budget_are_refused_and_given_back() {
    let (closed_tx, mut closed_rx) = tokio::sync::mpsc::unbounded_channel::<bool>();
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let url = upstream(move |_, mut s| {
        let closed = closed_tx.clone();
        let seen = seen.clone();
        async move {
            let mut head = Vec::new();
            let mut b = [0u8; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                match s.read(&mut b).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => head.extend_from_slice(&b[..n]),
                }
            }
            seen.fetch_add(1, Ordering::SeqCst);
            if String::from_utf8_lossy(&head).starts_with("GET /big") {
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8192\r\n\r\n")
                    .await;
                // More than the budget, and not the whole answer: the gateway stops reading it.
                let _ = s.write_all(&[b'x'; 6000]).await;
                let _ = closed.send(closed_within(&mut s, Duration::from_secs(10)).await);
            } else {
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1024\r\n\r\n")
                    .await;
                let _ = s.write_all(&[b'x'; 1024]).await;
            }
        }
    })
    .await;
    let w = World::with(Opts {
        caps: Some(Caps {
            held_bytes_per_tenant: 4096,
            ..Caps::default()
        }),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (sa, sb) = apps(&w, &url).await;
    let wt = w.token_for(&sa, sa.live, Env::Live);
    let host = format!("orders.api.{INTERNAL_HOST}");
    let auth = format!("Bearer {wt}");

    let r = w
        .send(Req::get(&host, "/big").header("Authorization", &auth))
        .await
        .unwrap();
    refused_with(&r, 503, "unavailable", "an answer over the held budget");
    assert_eq!(r.header("retry-after"), Some("1"));
    let gone = tokio::time::timeout(Duration::from_secs(20), closed_rx.recv())
        .await
        .expect("the upstream reports")
        .unwrap();
    assert!(gone, "the called app's connection stayed open");
    assert_eq!(w.rt.limiter.held_bytes(), 0);

    // A request body over the budget never reaches the called app.
    let before = hits.load(Ordering::SeqCst);
    let r = w
        .send(
            Req::post(&host, "/orders")
                .header("Authorization", &auth)
                .header("Content-Type", "application/octet-stream")
                .body(vec![b'y'; 5000]),
        )
        .await
        .unwrap();
    refused_with(&r, 503, "unavailable", "a request over the held budget");
    assert_eq!(hits.load(Ordering::SeqCst), before);
    assert_eq!(w.rt.limiter.held_bytes(), 0);

    // A request body counts while it arrives (Kimi re-check of G-3c, finding 2): 2000 bytes of
    // a body still on its way are held, so a second request of 3000 bytes is refused.
    let mut slow = w.connect_as(&wt).await;
    slow.write_all(
        format!(
            "POST /orders HTTP/1.1\r\nHost: {host}\r\nAuthorization: {auth}\r\n\
             Content-Type: application/octet-stream\r\nContent-Length: 3000\r\n\r\n"
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    slow.write_all(&[b'z'; 2000]).await.unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while w.rt.limiter.held_bytes() < 2000 && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(w.rt.limiter.held_bytes(), 2000);
    let r = w
        .send(
            Req::post(&host, "/orders")
                .header("Authorization", &auth)
                .header("Content-Type", "application/octet-stream")
                .body(vec![b'y'; 3000]),
        )
        .await
        .unwrap();
    refused_with(
        &r,
        503,
        "unavailable",
        "a request next to one still arriving",
    );
    assert_eq!(hits.load(Ordering::SeqCst), before);
    drop(slow);
    let end = Instant::now() + Duration::from_secs(5);
    while w.rt.limiter.held_bytes() != 0 && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(w.rt.limiter.held_bytes(), 0);

    // Control: a call within the budget passes, and its bytes are given back once it went out.
    let r = w
        .send(Req::get(&host, "/small").header("Authorization", &auth))
        .await
        .unwrap();
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.body.len(), 1024);
    assert_eq!(r.header("content-length"), Some("1024"));
    let end = Instant::now() + Duration::from_secs(5);
    while w.rt.limiter.held_bytes() != 0 && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(w.rt.limiter.held_bytes(), 0);
    assert_eq!(
        call_rows(&w, &sb, &sa).await,
        // The slow request broke off when its connection closed: 400.
        vec![Some(200), Some(400), Some(503), Some(503), Some(503)]
    );
}
