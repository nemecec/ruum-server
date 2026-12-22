//! Reports with a session (card GW-2, Kimi review 4): their time, their places, their size, and the
//! memory that the worst report costs. A test binary of its own with one test: it reads the memory
//! of the whole process.

mod support;

use support::*;

use ruum_gateway::own_bodies::{OwnBodyConfig, REPORT_BYTES, Share};
use ruum_testkit::gateway::{self, Access, Env, GatewayWorld, Req, Resp};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const T: Duration = Duration::from_secs(20);
const REPORTS: &str = "/.ruum-report/v1/reports";

/// What `deploy/staging/tests/run.sh` counts for a report.
const PLANNED: usize = 20 << 20;

/// A line of `/proc/self/status` in bytes (Linux; `None` elsewhere, where the memory is not
/// checked).
fn status(line: &str) -> Option<usize> {
    let all = std::fs::read_to_string("/proc/self/status").ok()?;
    let kib = all.lines().find_map(|l| l.strip_prefix(line))?;
    let kib = kib.trim_start_matches(':').trim().trim_end_matches("kB");
    Some(kib.trim().parse::<usize>().ok()? * 1024)
}

/// Starts the count of the most memory of this process again; its memory now.
fn count_again() -> Option<usize> {
    std::fs::write("/proc/self/clear_refs", "5").ok()?;
    status("VmRSS")
}

/// A world with a public app; its host.
async fn scene(own_bodies: OwnBodyConfig) -> (World, String) {
    let w = World::with(Opts {
        own_bodies,
        ..Opts::default()
    })
    .await
    .unwrap();
    let t = w.seed_tenant("plaza").await.unwrap();
    w.set_public_approval(&t, true).await.unwrap();
    let a = w.seed_app(&t, "board", Access::Public).await.unwrap();
    let files = gateway::files(&[("index.html", b"hi")]);
    let d = w
        .seed_deployment(&a, Env::Live, &files, None)
        .await
        .unwrap();
    w.set_live(&a, &d).await.unwrap();
    (w, format!("board.plaza.{APPS_DOMAIN}"))
}

async fn send(w: &World, req: Req) -> Resp {
    gateway::http::send(w.gateway, &req, T)
        .await
        .expect("the gateway answers")
}

/// The report session of a new anonymous visitor: its cookie and its CSRF token.
async fn session(w: &World, host: &str) -> (String, String) {
    let state = format!("{}statestate", uuid::Uuid::now_v7().simple());
    let handoff = format!("/.ruum/v1/reports/handoff?state={state}");
    let handoff = Req::get(host, &handoff)
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-Dest", "document");
    let h = send(w, handoff).await;
    let to = url::Url::parse(h.header("location").expect("a redirect")).unwrap();
    let (_, code) = to.query_pairs().find(|(k, _)| k == "code").unwrap();
    let redeem = Req::post(PLATFORM_HOST, "/.ruum-report/v1/session")
        .header("Cookie", &format!("__Host-ruum_report_state={state}"))
        .json(&serde_json::json!({ "code": code, "state": state }));
    let r = send(w, redeem).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let cookie = cookie_value(&r, "__Host-ruum_report").unwrap();
    let csrf = r.json().unwrap()["csrf_token"]
        .as_str()
        .unwrap()
        .to_string();
    (format!("__Host-ruum_report={cookie}"), csrf)
}

fn form(parts: &[(&str, &str)]) -> String {
    let mut body = String::new();
    for (name, value) in parts {
        body.push_str(&format!(
            "--b\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        ));
    }
    body + "--b--\r\n"
}

async fn file(w: &World, (cookie, csrf): &(String, String), body: String) -> Resp {
    let req = Req::post(PLATFORM_HOST, REPORTS)
        .header("Cookie", cookie)
        .header("Ruum-Report-Csrf", csrf)
        .header("Content-Type", "multipart/form-data; boundary=b")
        .body(body);
    send(w, req).await
}

/// Starts a report with a session and never ends its body.
async fn start(w: &World, (cookie, csrf): &(String, String)) -> TcpStream {
    let mut s = TcpStream::connect(w.gateway).await.unwrap();
    let head = format!(
        "POST {REPORTS} HTTP/1.1\r\nHost: {PLATFORM_HOST}\r\nCookie: {cookie}\r\n\
         Ruum-Report-Csrf: {csrf}\r\nContent-Type: multipart/form-data; boundary=b\r\n\
         Content-Length: 5000\r\n\r\n--b"
    );
    s.write_all(head.as_bytes()).await.unwrap();
    s
}

/// Everything until the gateway closes the connection.
async fn rest(s: &mut TcpStream) -> String {
    let mut all = Vec::new();
    let read = tokio::time::timeout(T, s.read_to_end(&mut all));
    let _ = read.await.expect("the gateway closes the connection");
    String::from_utf8_lossy(&all).into_owned()
}

async fn until_open(w: &World, want: usize) {
    let end = Instant::now() + T;
    while w.gw.own_bodies.open() != want {
        assert!(Instant::now() < end, "{} open", w.gw.own_bodies.open());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// JSON of at most `size` bytes that takes the most memory: objects of one entry in one another,
/// as deep as the parser goes, in an array.
fn dense(size: usize) -> String {
    let one = format!("{}0{}", "{\"\":".repeat(120), "}".repeat(120));
    let n = (size - 2) / (one.len() + 1);
    format!("[{}]", vec![one; n].join(","))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reports_have_a_time_places_and_a_size_that_bounds_their_memory() {
    // 1. The memory and the size, with the limits of production.
    let (w, host) = scene(OwnBodyConfig::default()).await;
    let who = session(&w, &host).await;
    // `attach_logs` is wrong, so the gateway refuses after it parsed the rest, before the core.
    let report = |json: &str| {
        form(&[
            ("description", "x"),
            ("context", json),
            ("attach_logs", "?"),
        ])
    };
    let room = REPORT_BYTES - report("").len();
    let body = report(&dense(room));
    assert!(body.len() <= REPORT_BYTES && body.len() > REPORT_BYTES - 1024);
    let before = count_again();
    let r = file(&w, &who, body).await;
    assert_eq!(r.status, 422, "{}", r.text());
    assert!(r.text().contains("attach_logs"), "{}", r.text());
    assert!(before.is_some() || !cfg!(target_os = "linux"));
    if let Some(before) = before {
        let took = status("VmHWM").expect("VmHWM").saturating_sub(before);
        eprintln!("the worst report took {took} bytes");
        // The lower bound shows that the count works.
        assert!((4 << 20..PLANNED).contains(&took), "{took} bytes");
    }
    let r = file(&w, &who, report(&dense(room + 2048))).await;
    assert_eq!(r.status, 413, "{}", r.text());
    assert!(r.text().contains("The report is too large"), "{}", r.text());
    assert_eq!(r.header("ruum-report-address"), Some("proxy"));
    // An ordinary report with the longest description still goes in.
    let long = "d".repeat(5000);
    let r = file(&w, &who, form(&[("description", &long)])).await;
    assert_eq!(r.status, 201, "{}", r.text());
    drop(w);

    // 2. The time and the places of a report whose body does not end.
    let wide = Share {
        per_address: 100,
        per_tenant: 100,
        global: 100,
        time: T,
        bytes: usize::MAX,
    };
    let (w, host) = scene(OwnBodyConfig {
        telemetry: wide,
        session: wide,
        sign_in: wide,
        report: Share {
            per_address: 2,
            time: Duration::from_secs(3),
            ..wide
        },
    })
    .await;
    let who = session(&w, &host).await;
    let mut one = start(&w, &who).await;
    let _two = start(&w, &who).await;
    until_open(&w, 2).await;
    let refused = rest(&mut start(&w, &who).await).await;
    assert!(refused.starts_with("HTTP/1.1 503"), "{refused}");
    assert!(refused.contains("ruum-report-address: proxy"), "{refused}");
    // Reports take no place of the session requests.
    let other = session(&w, &host).await;
    let late = rest(&mut one).await;
    assert!(late.starts_with("HTTP/1.1 408"), "{late}");
    assert!(late.contains("ruum-report-address: proxy"), "{late}");
    until_open(&w, 0).await;
    let r = file(&w, &other, form(&[("description", "x")])).await;
    assert_eq!(r.status, 201, "{}", r.text());
}
