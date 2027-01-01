//! The stop of the real `ruum-runtime-api` process while it delivers an event (cards SERVSAFE and R-6c). The
//! core and the app are servers of this test.

use axum::extract::Request;
use axum::http::StatusCode;
use axum::{Json, Router};
use ruum_core::apps::events::delivery::wire::{
    ADDRESS, AddressAnswer, CLAIM, ClaimAnswer, DONE, DeliveryRef, DoneAnswer, EventBody,
    EventRequest, START, StartAnswer,
};
use ruum_core::apps::jobs::wire as jobs;
use ruum_core::apps::runtime_api::wire::{PREFIX, SignedUserToken};
use ruum_core::apps::workload_tokens::WorkloadTokenIssuer;
use ruum_core::{NodeId, TenantId};
use serde_json::{Value, json};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

const ISSUER: &str = "https://ruum.test";

#[derive(Default)]
struct Seen {
    /// The app got the event.
    called: AtomicUsize,
    /// The app answered it.
    answered: AtomicBool,
    claims: AtomicUsize,
    done: Mutex<Vec<Value>>,
}

async fn listen(router: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, router).await });
    url
}

/// An app that takes 3 s for an event.
async fn slow_app(seen: Arc<Seen>) -> String {
    listen(Router::new().fallback(move || {
        let seen = seen.clone();
        async move {
            seen.called.fetch_add(1, SeqCst);
            tokio::time::sleep(Duration::from_secs(3)).await;
            seen.answered.store(true, SeqCst);
            StatusCode::OK
        }
    }))
    .await
}

/// A core with one due event for the app at `app`.
async fn core(seen: Arc<Seen>, app: String) -> String {
    let delivery = DeliveryRef {
        tenant_id: TenantId::new(),
        app_id: NodeId::new(),
        subscription_id: Uuid::now_v7(),
        delivery_id: Uuid::now_v7(),
        claim_id: Uuid::now_v7(),
    };
    let answer = move |request: Request| {
        let (seen, app) = (seen.clone(), app.clone());
        async move {
            let path = request.uri().path().to_owned();
            let body = axum::body::to_bytes(request.into_body(), 1 << 20).await;
            let path = path.strip_prefix(PREFIX).unwrap_or_default();
            let answer = if path == jobs::CLAIM {
                json!(jobs::ClaimAnswer { runs: Vec::new() })
            } else if path == CLAIM {
                let first = seen.claims.fetch_add(1, SeqCst) == 0;
                let deliveries = if first { vec![delivery] } else { Vec::new() };
                json!(ClaimAnswer { deliveries })
            } else if path == START {
                json!(StartAnswer::Ready(EventRequest {
                    deployment_id: Uuid::now_v7(),
                    path: "/events".into(),
                    user_token: SignedUserToken("token".into()),
                    body: EventBody("{}".into()),
                    trace: None,
                }))
            } else if path == ADDRESS {
                let upstream_url = Some(app);
                json!(AddressAnswer::Ready { upstream_url })
            } else if path == DONE {
                let done = serde_json::from_slice(&body.unwrap()).unwrap();
                seen.done.lock().unwrap().push(done);
                json!(DoneAnswer {
                    recorded: true,
                    more: false
                })
            } else {
                return (StatusCode::NOT_FOUND, Json(Value::Null));
            };
            (StatusCode::OK, Json(answer))
        }
    };
    listen(Router::new().fallback(answer)).await
}

/// Ends the process with the test.
struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// At SIGTERM the process claims no event any more, and ends with 0 once the one that runs is done.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_process_ends_after_the_event_that_it_delivers() {
    let seen = Arc::new(Seen::default());
    let core = core(seen.clone(), slow_app(seen.clone()).await).await;
    let dir = std::env::temp_dir().join(format!("ruum-stop-{}", Uuid::now_v7().simple()));
    std::fs::create_dir(&dir).unwrap();
    let file = |name: &str, text: String| {
        std::fs::write(dir.join(name), text).unwrap();
        dir.join(name)
    };
    let keys = WorkloadTokenIssuer::generate(ISSUER).jwks().to_string();
    let log = dir.join("log");
    let out = std::fs::File::create(&log).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_ruum-runtime-api"))
        .env_clear()
        .env("RUST_LOG", "info")
        .env("RUUM_RUNTIME_BIND", "127.0.0.1:0")
        .env("RUUM_RUNTIME_ISSUER", ISSUER)
        .env("RUUM_RUNTIME_INTERNAL_URL", core)
        .env(
            "RUUM_RUNTIME_WORKLOAD_JWKS_FILE",
            file("workload.json", keys.clone()),
        )
        .env("RUUM_RUNTIME_USER_JWKS_FILE", file("user.json", keys))
        .env("RUUM_RUNTIME_CALLER_NETWORK", "core")
        .env(
            "RUUM_RUNTIME_JOBS_TOKEN_FILE",
            file("token", "t".repeat(40)),
        )
        .env("RUUM_RUNTIME_APP_EVENTS", "on")
        .stdin(Stdio::null())
        .stderr(out.try_clone().unwrap())
        .stdout(out)
        .spawn()
        .unwrap();
    let mut process = Process(child);
    let log = || std::fs::read_to_string(&log).unwrap();

    let begun = Instant::now();
    while seen.called.load(SeqCst) == 0 {
        assert!(begun.elapsed() < Duration::from_secs(60), "{}", log());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let pid = process.0.id().to_string();
    assert!(
        Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    let begun = Instant::now();
    while !log().contains("the stop signal came") {
        assert!(begun.elapsed() < Duration::from_secs(10), "{}", log());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // A claim that was on its way may still arrive.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let claims = seen.claims.load(SeqCst);
    let status = loop {
        if let Some(status) = process.0.try_wait().unwrap() {
            break status;
        }
        assert!(begun.elapsed() < Duration::from_secs(40), "{}", log());
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(status.code(), Some(0), "{}", log());
    assert!(seen.answered.load(SeqCst), "the event was cut: {}", log());
    let done = seen.done.lock().unwrap().clone();
    assert_eq!(done.len(), 1, "{}", log());
    assert_eq!(
        (&done[0]["end"]["outcome"], &done[0]["end"]["status"]),
        (&json!("answered"), &json!(200))
    );
    assert_eq!(
        (seen.called.load(SeqCst), seen.claims.load(SeqCst)),
        (1, claims)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
