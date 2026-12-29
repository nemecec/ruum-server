//! What the rechecks of the app gateways cost the core (card LR-3): a measurement, not a check.

mod common;

use axum::body::Body;
use axum::http::Request;
use common::Fail;
use common::apps::run_group;
use futures::stream::{self, StreamExt};
use ruum_core::identity::app_sign_in::wire::{PREFIX, SessionRequest};
use ruum_core::identity::app_sign_in::{AppBinding, NewAppCode};
use ruum_testkit::fixtures::Who;
use std::time::{Duration, Instant};
use tower::ServiceExt;

/// The processor time of this process, in ticks of 10 ms.
fn ticks() -> u64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let after = stat.rsplit(')').next().unwrap_or_default();
    let field = |n: usize| after.split_whitespace().nth(n).and_then(|v| v.parse().ok());
    field(11).unwrap_or(0) + field(12).unwrap_or(0)
}

/// 1024 sign-ins, as many as one gateway may have open answers, and the question of a recheck
/// about each, over and over: first as fast as the core can, then at the rate of the rechecks of
/// one gateway and of two.
///
/// ```sh
/// RUUM_SUITE_BACKEND=postgres RUUM_SUITE_AUTHZ=spicedb cargo test --release -p ruum-testkit \
///   --test recheck_load -- --ignored --nocapture
/// ```
///
/// A test world has 3 connections to the database (`WORLD_POOL_SIZE` of the testkit) and a server
/// 10 (`RUUM_DB_MAX_CONNECTIONS`): change the first for numbers of a server. With 10 on the build
/// server (December 2026) one core answered 270 to 300 questions a second, 3.8 ms of a processor
/// each.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement (about 1 minute)"]
async fn measure_the_session_questions_of_1024_open_answers() {
    let case = case!(
        "the_session_questions_of_1024_open_answers",
        ["getNode"],
        "what the rechecks of the gateways cost the core (card LR-3)",
        |cx| {
            let a = cx.a();
            let s = &cx.state.services;
            let binding = AppBinding::live(a.id, a.app);
            let user = a.user_id(Who::Member);
            let (platform, _) = s.identity.create_session(user, None).await.unwrap();
            let mut questions = Vec::new();
            for _ in 0..1024 {
                let code = NewAppCode {
                    binding,
                    user,
                    platform_session: platform.id,
                    state: "state".into(),
                };
                let code = s.identity.create_app_code(code).await.unwrap();
                let session = s.identity.redeem_app_code(&binding, &code, "state").await;
                let (_, session) = session.unwrap().unwrap();
                questions
                    .push(serde_json::to_string(&SessionRequest { binding, session }).unwrap());
            }
            let router = ruum_api::internal::gateway::router(cx.state.clone());
            let ask = |i: usize| {
                let req = Request::post(format!("{PREFIX}/session"))
                    .header("content-type", "application/json")
                    .body(Body::from(questions[i % questions.len()].clone()))
                    .unwrap();
                let router = router.clone();
                async move {
                    let from = Instant::now();
                    let r = router.oneshot(req).await.unwrap();
                    assert_eq!(r.status(), 200);
                    from.elapsed()
                }
            };
            let window = Duration::from_secs(10);
            // 0: as fast as 16 at once go.
            for rate in [0, 350, 700] {
                let (from, cpu) = (Instant::now(), ticks());
                let mut times: Vec<Duration> = if rate == 0 {
                    stream::iter(0..)
                        .take_while(|_| std::future::ready(from.elapsed() < window))
                        .map(ask)
                        .buffer_unordered(16)
                        .collect()
                        .await
                } else {
                    let mut tick =
                        tokio::time::interval(Duration::from_secs_f64(1.0 / f64::from(rate)));
                    let due = stream::poll_fn(move |c| tick.poll_tick(c).map(Some));
                    due.enumerate()
                        .take_while(|_| std::future::ready(from.elapsed() < window))
                        .map(|(i, _)| ask(i))
                        .buffer_unordered(1024)
                        .collect()
                        .await
                };
                let took = from.elapsed().as_secs_f64();
                let cpu = (ticks() - cpu) as f64 / 100.0;
                times.sort();
                let at = |p: usize| times[(times.len() * p / 100).min(times.len() - 1)];
                println!(
                    "asked for {rate}/s: {:.0}/s, p50 {:?}, p99 {:?}, max {:?}, processor {:.2} \
                     cores, {:.2} ms for each",
                    times.len() as f64 / took,
                    at(50),
                    at(99),
                    at(100),
                    cpu / took,
                    cpu * 1000.0 / times.len() as f64,
                );
            }
            Ok::<(), Fail>(())
        }
    );
    run_group("the load of the rechecks", vec![case]).await;
}
