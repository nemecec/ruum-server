//! Card REPORT-5 (backlog T-325): the visit map shared by the gateway replicas. Two real
//! `ruum-gateway` listeners (two replicas with one key) -> the real `ruum-api` internal listener ->
//! `ruum-core` on the in-memory services. A signed-in visitor's browser batch reaches replica B
//! (its raw copy's locator lands in B's own map), and the report is made, previewed and filed on
//! replica A: with the shared visit map the preview shows the reporter's raw value and the report
//! attaches the raw copy; without it (the control, the state before this card) neither.
//!
//! The review of REPORT-5: only an app whose reports are on (the server switch and the app's
//! `report_widget.enabled`) writes to the shared visit map; another app keeps its traces and
//! locators in the serving replica's own map, as before this card.

mod support;

use support::*;

use ruum_core::apps::settings::{SettingsInput, WidgetInput};
use ruum_gateway::reports::{MemoryReportStore, ReportStore};
use ruum_gateway::session::page_visit;
use ruum_gateway::visit_store::{MemoryVisitStore, PgVisitStore, VisitStore};
use ruum_testkit::gateway::{self, GatewayWorld, Req};
use serde_json::json;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

const PLATFORM: &str = "ruum.localhost";

async fn send_at(at: SocketAddr, req: Req) -> gateway::Resp {
    gateway::http::send(at, &req, Duration::from_secs(20))
        .await
        .expect("gateway response")
}

/// Signs `u` in on `host` (replica A): the cookie header (the session), the visit and the page's
/// code.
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

/// The press on `page`, the handoff and `createReportSession` on `at`: the report cookie header and
/// the CSRF token.
async fn report_session(at: SocketAddr, host: &str, cookies: &str, page: &str) -> (String, String) {
    let named = press_report(at, host, cookies, "", page, "").await;
    let st = format!("{}{}", uuid::Uuid::now_v7().simple(), "statestate");
    let h = send_at(
        at,
        Req::get(
            host,
            &format!("/.ruum/v1/reports/handoff?state={st}{named}"),
        )
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-Dest", "document")
        .header("Cookie", cookies),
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
    let r = send_at(
        at,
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

/// What [`report_across`] saw: the reporter's raw value in the preview, the number of raw
/// records of the filed report, and the entries that the flushes of replicas A and B stored in
/// the shared visit map.
type Across = (serde_json::Value, i64, (u64, u64));

/// A signed-in visit with one proxied request on replica A, a batch that reached replica B,
/// and a report previewed and filed on A. `app_widget`: the app's `report_widget.enabled`; with
/// it off there is no report.
async fn report_across(w: &World, app_widget: bool) -> Across {
    let (a, b) = (w.gateway, w.gateway2.expect("a second replica"));
    let gw2 = w.gw2.clone().expect("a second replica");
    let (t, app, u, host) = app_scene(w).await;
    let ctx = w.owner_ctx(World::tenant_id(&t).unwrap()).unwrap();
    w.state
        .services
        .apps
        .update_settings(
            &ctx,
            World::node_id(&app.id).unwrap(),
            SettingsInput {
                raw_copy_days: Some(7),
                report_widget: Some(WidgetInput {
                    enabled: Some(app_widget),
                    position: None,
                }),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    // A live deployment that replica A proxies to an upstream, so a request starts a trace.
    let live = w
        .seed_deployment(
            &app,
            gateway::Env::Live,
            &gateway::files(&[("index.html", b"hi")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&app, &live).await.unwrap();
    let echo = gateway::Echo::start().await;
    w.set_upstream(&live, &echo.url).await.unwrap();
    // The page that reports is that proxied request; its answer has the proof of its trace.
    let (cookies, visit, page) = signed_in(w, &u, &host).await;
    let first = send_at(
        a,
        Req::get(&host, "/")
            .header("Cookie", &cookies)
            .header("Sec-Fetch-Site", "same-origin"),
    )
    .await;
    let proof = trace_proof(&first).expect("a proof of the trace");
    assert!(w.gw.visits.traces(&visit).is_empty(), "nothing is kept yet");
    assert_eq!(echo.hits(), 1);
    let r = send_at(
        b,
        Req::post(&host, "/.ruum/v1/telemetry")
            .header("Cookie", &cookies)
            .json(
                &json!({ "page": page, "traces": [proof], "events": [{ "kind": "error", "at": "2026-01-01T00:00:00Z",
                "template": "Cannot save {order}", "fields": { "order": "r5-order-7" } }] }),
            ),
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.text());
    // The trace and the locator are in B's own map, not in A's.
    assert_eq!(gw2.visits.traces(&visit).len(), 1);
    assert_eq!(gw2.visits.records(&visit).len(), 1);
    assert!(w.gw.visits.records(&visit).is_empty());
    // What the flushers of both replicas do about once a second.
    let stored = (
        w.gw.shared_visits.flush(&w.gw.visits).await.unwrap(),
        gw2.shared_visits.flush(&gw2.visits).await.unwrap(),
    );

    if !app_widget {
        // Reports are off for the app: there is no handoff either (card GATEWAY-3).
        let h = send_at(
            a,
            Req::get(
                &host,
                &format!("/.ruum/v1/reports/handoff?state={}", "s".repeat(40)),
            )
            .header("Cookie", &cookies)
            .header("Sec-Fetch-Mode", "navigate")
            .header("Sec-Fetch-Dest", "document"),
        )
        .await;
        assert_eq!(h.status, 404, "{}", h.text());
        return (serde_json::Value::Null, 0, stored);
    }
    let (report, csrf) = report_session(a, &host, &cookies, &page).await;
    let p = send_at(
        a,
        Req::get(PLATFORM, "/.ruum-report/v1/preview")
            .header("Cookie", &report)
            .header("Ruum-Report-Csrf", &csrf),
    )
    .await;
    assert_eq!(p.status, 200, "{}", p.text());
    let preview = p.json().unwrap();
    // The core finds the visit's records either way; the reporter's own raw value needs the
    // raw copy's locator, which only the visit map gives.
    assert_eq!(
        preview["records"].as_array().map(Vec::len),
        Some(1),
        "{preview}"
    );
    let raw_value = preview["records"][0]["personal_fields"][0]["value"].clone();
    // The page sends the IDs of the records that it showed (review T-5, PV-4).
    let seen = json!([preview["records"][0]["id"]]);
    let body = format!(
        "--r5\r\nContent-Disposition: form-data; name=\"description\"\r\n\r\n\
         Saving fails\r\n--r5\r\nContent-Disposition: form-data; name=\"records\"\r\n\r\n\
         {seen}\r\n--r5--\r\n"
    );
    let filed = send_at(
        a,
        Req::post(PLATFORM, "/.ruum-report/v1/reports")
            .header("Cookie", &report)
            .header("Ruum-Report-Csrf", &csrf)
            .header("Content-Type", "multipart/form-data; boundary=r5")
            .body(body),
    )
    .await;
    assert_eq!(filed.status, 201, "{}", filed.text());
    let reports = w.app_reports(&app).await.unwrap();
    assert_eq!(reports.len(), 1);
    (
        raw_value,
        reports[0]["raw_records"].as_i64().unwrap_or(-1),
        stored,
    )
}

/// The server switch of the report widget (`reports.widgetEnabled`) on.
fn reports_switch_on() -> ruum_gateway::telemetry::TelemetryConfig {
    ruum_gateway::telemetry::TelemetryConfig {
        report_widget_enabled: true,
        ..Default::default()
    }
}

type Stores = (Option<Arc<dyn ReportStore>>, Option<Arc<dyn ReportStore>>);

/// One report store for both replicas.
fn shared_report_store() -> Stores {
    let s: Arc<dyn ReportStore> = Arc::new(MemoryReportStore::new());
    (Some(s.clone()), Some(s))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_report_on_one_replica_attaches_the_records_of_another() {
    let (report_store, replica_store) = shared_report_store();
    let visits: Arc<dyn VisitStore> = Arc::new(MemoryVisitStore::new());
    let w = World::with(Opts {
        report_store,
        replica_store,
        visit_store: Some(visits.clone()),
        replica_visit_store: Some(visits),
        telemetry: reports_switch_on(),
        ..Opts::default()
    })
    .await
    .unwrap();
    assert_eq!(
        report_across(&w, true).await,
        (json!("r5-order-7"), 1, (0, 2))
    );
}

/// The control: two replicas without the shared visit map (the state before this card) file
/// the report without the record whose batch reached the other replica.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_the_shared_map_a_report_misses_the_other_replicas_records() {
    let (report_store, replica_store) = shared_report_store();
    let w = World::with(Opts {
        report_store,
        replica_store,
        telemetry: reports_switch_on(),
        ..Opts::default()
    })
    .await
    .unwrap();
    assert_eq!(
        report_across(&w, true).await,
        (serde_json::Value::Null, 0, (0, 0))
    );
}

/// The review of REPORT-5: with the server switch off (the default, and staging's state), the
/// shared visit map stores nothing of the app, so the report has the serving replica's records
/// only, as before this card.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_the_reports_switch_off_nothing_goes_to_the_shared_map() {
    let (report_store, replica_store) = shared_report_store();
    let memory = Arc::new(MemoryVisitStore::new());
    let visits: Arc<dyn VisitStore> = memory.clone();
    let w = World::with(Opts {
        report_store,
        replica_store,
        visit_store: Some(visits.clone()),
        replica_visit_store: Some(visits),
        ..Opts::default()
    })
    .await
    .unwrap();
    assert_eq!(
        report_across(&w, true).await,
        (serde_json::Value::Null, 0, (0, 0))
    );
    assert!(memory.is_empty());
}

/// The same when the switch is on and the app's own `report_widget.enabled` is off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_the_apps_widget_off_nothing_goes_to_the_shared_map() {
    let (report_store, replica_store) = shared_report_store();
    let memory = Arc::new(MemoryVisitStore::new());
    let visits: Arc<dyn VisitStore> = memory.clone();
    let w = World::with(Opts {
        report_store,
        replica_store,
        visit_store: Some(visits.clone()),
        replica_visit_store: Some(visits),
        telemetry: reports_switch_on(),
        ..Opts::default()
    })
    .await
    .unwrap();
    assert_eq!(
        report_across(&w, false).await,
        (serde_json::Value::Null, 0, (0, 0))
    );
    assert!(memory.is_empty());
}

/// The same on Postgres (migration 0046): two visit stores on two pools of one database, as two
/// replicas with two processes have.
#[sqlx::test(migrations = "../../migrations")]
async fn replicas_share_the_visit_map_through_postgres(pool: sqlx::PgPool) {
    // The world's gateways get their key from the world; the stores' sealing key must be the
    // same on both replicas, which two stores of one key give.
    let tokens =
        ruum_gateway::token::UserTokenSigner::from_seed("https://ruum.localhost", [6u8; 32])
            .unwrap();
    let second = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    let (report_store, replica_store) = shared_report_store();
    let w = World::with(Opts {
        report_store,
        replica_store,
        visit_store: Some(Arc::new(PgVisitStore::new(pool.clone(), &tokens))),
        replica_visit_store: Some(Arc::new(PgVisitStore::new(second, &tokens))),
        telemetry: reports_switch_on(),
        ..Opts::default()
    })
    .await
    .unwrap();
    assert_eq!(
        report_across(&w, true).await,
        (json!("r5-order-7"), 1, (0, 2))
    );
}

/// A store whose writes take a while, as a busy database's do.
struct SlowStore(MemoryVisitStore);

#[async_trait::async_trait]
impl VisitStore for SlowStore {
    async fn claim(
        &self,
        claims: &[ruum_gateway::visit_store::TraceClaim],
        max: usize,
        tenant_max: usize,
    ) -> ruum_gateway::reports::StoreResult<Vec<bool>> {
        self.0.claim(claims, max, tenant_max).await
    }
    async fn put(
        &self,
        entries: &[ruum_gateway::visit_store::StoredEntry],
        ttl: Duration,
        max: usize,
        tenant_max: usize,
    ) -> ruum_gateway::reports::StoreResult<u64> {
        tokio::time::sleep(Duration::from_millis(400)).await;
        self.0.put(entries, ttl, max, tenant_max).await
    }
    async fn get(
        &self,
        tenant: ruum_core::TenantId,
        visit: [u8; 32],
    ) -> ruum_gateway::reports::StoreResult<Vec<(ruum_gateway::visit_store::EntryKind, String)>>
    {
        self.0.get(tenant, visit).await
    }
    async fn sweep(&self) -> ruum_gateway::reports::StoreResult<u64> {
        self.0.sweep().await
    }
}

/// Card CONSENT-1 (Kimi review 2): the answer to the press comes when the page's traces are in the
/// shared map, so a report on another replica never starts without them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_press_answers_when_every_replica_can_read_its_traces() {
    let (report_store, replica_store) = shared_report_store();
    let visits: Arc<dyn VisitStore> = Arc::new(SlowStore(MemoryVisitStore::new()));
    let w = World::with(Opts {
        report_store,
        replica_store,
        visit_store: Some(visits.clone()),
        replica_visit_store: Some(visits),
        telemetry: reports_switch_on(),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (a, b) = (w.gateway, w.gateway2.expect("a second replica"));
    let gw2 = w.gw2.clone().expect("a second replica");
    // No round of its own for an hour: only the press asks for one. The first tick comes at once.
    let flusher =
        ruum_gateway::visit_store::spawn_visit_flusher(gw2.clone(), Duration::from_secs(3600));
    let (_, app, u, host) = app_scene(&w).await;
    let live = w
        .seed_deployment(
            &app,
            gateway::Env::Live,
            &gateway::files(&[("index.html", b"hi")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&app, &live).await.unwrap();
    let echo = gateway::Echo::start().await;
    w.set_upstream(&live, &echo.url).await.unwrap();
    let (cookies, visit, page) = signed_in(&w, &u, &host).await;
    let first = send_at(
        a,
        Req::get(&host, "/")
            .header("Cookie", &cookies)
            .header("Sec-Fetch-Site", "same-origin"),
    )
    .await;
    let proof = trace_proof(&first).expect("a proof of the trace");
    let r = send_at(
        b,
        Req::post(&host, "/.ruum/v1/reports/open")
            .header("Cookie", &cookies)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Mode", "navigate")
            .header("Sec-Fetch-Dest", "document")
            .body(format!("page={page}&traces={proof}")),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.text());
    // Replica A reads at once what the press on B kept.
    let tenant = World::tenant_id(&app.tenant).unwrap();
    let (traces, _) = w.gw.shared_visits.fetch(&visit, tenant).await.unwrap();
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].trace_id, proof[..32]);
    flusher.abort();
}

/// What replica `at` keeps of the traces of an anonymous page.
fn kept(gw: &ruum_gateway::Gateway, page: &str) -> Vec<String> {
    let all = gw.visits.claimed_traces(page).into_iter();
    all.map(|t| t.trace_id).collect()
}

/// Kimi's independent review of CONSENT-1, finding 1: a page shows the proof of its trace on
/// replica A. Another page that got a copy of the proof shows it on replica B, with a batch and with
/// the press: it has the trace on no replica, and the first page still has it.
async fn a_copied_proof_gives_nothing_on_another_replica(
    visit_store: Arc<dyn VisitStore>,
    replica_visit_store: Arc<dyn VisitStore>,
) {
    let (report_store, replica_store) = shared_report_store();
    let w = World::with(Opts {
        report_store,
        replica_store,
        visit_store: Some(visit_store),
        replica_visit_store: Some(replica_visit_store),
        telemetry: reports_switch_on(),
        ..Opts::default()
    })
    .await
    .unwrap();
    let (a, b) = (w.gateway, w.gateway2.expect("a second replica"));
    let gw2 = w.gw2.clone().expect("a second replica");
    let t = w.seed_tenant("plaza").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let app = w
        .seed_app(&t, "shop", gateway::Access::Public)
        .await
        .unwrap();
    let live = w
        .seed_deployment(
            &app,
            gateway::Env::Live,
            &gateway::files(&[("index.html", b"hi")]),
            None,
        )
        .await
        .unwrap();
    w.set_live(&app, &live).await.unwrap();
    let echo = gateway::Echo::start().await;
    w.set_upstream(&live, &echo.url).await.unwrap();
    let host = format!("shop.plaza.{APPS_DOMAIN}");
    let first = send_at(
        a,
        Req::get(&host, "/").header("Sec-Fetch-Site", "same-origin"),
    )
    .await;
    let proof = trace_proof(&first).expect("a proof of the trace");
    let (mine, copier) = (
        ruum_gateway::session::random_value(),
        ruum_gateway::session::random_value(),
    );
    for (at, page) in [(a, &mine), (b, &copier)] {
        let r = send_at(
            at,
            Req::post(&host, "/.ruum/v1/telemetry")
                .json(&json!({ "page": page, "traces": [proof], "events": [] })),
        )
        .await;
        assert_eq!(r.status, 202, "{}", r.text());
    }
    assert!(kept(&w.gw, &mine).is_empty(), "nothing before the claim");
    w.gw.shared_visits.flush(&w.gw.visits).await.unwrap();
    gw2.shared_visits.flush(&gw2.visits).await.unwrap();
    // The press shows the proof once more.
    let flusher =
        ruum_gateway::visit_store::spawn_visit_flusher(gw2.clone(), Duration::from_secs(3600));
    press_report(b, &host, "", "", &copier, &proof).await;
    flusher.abort();
    assert_eq!(kept(&w.gw, &mine), vec![proof[..32].to_string()]);
    assert!(kept(&gw2, &copier).is_empty());
    let tenant = World::tenant_id(&t).unwrap();
    for gw in [&w.gw, &gw2] {
        let of = async |page: &str| gw.shared_visits.fetch(page, tenant).await.unwrap().0.len();
        assert_eq!((of(&mine).await, of(&copier).await), (1, 0));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_page_keeps_a_trace_across_replicas() {
    let visits: Arc<dyn VisitStore> = Arc::new(MemoryVisitStore::new());
    a_copied_proof_gives_nothing_on_another_replica(visits.clone(), visits).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn one_page_keeps_a_trace_across_replicas_through_postgres(pool: sqlx::PgPool) {
    let tokens =
        ruum_gateway::token::UserTokenSigner::from_seed("https://ruum.localhost", [6u8; 32])
            .unwrap();
    let second = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect_with((*pool.connect_options()).clone())
        .await
        .unwrap();
    a_copied_proof_gives_nothing_on_another_replica(
        Arc::new(PgVisitStore::new(pool.clone(), &tokens)),
        Arc::new(PgVisitStore::new(second, &tokens)),
    )
    .await;
}
