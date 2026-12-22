//! The fixed program of a build pod waits until the network policies hold for its pod before it
//! fetches or runs anything (card SBX-2, N-1). It runs here with the host's Node.js (Linux; CI and
//! the build server have it) and a local address in the place of the Kubernetes API.
#![cfg(target_os = "linux")]

use ruum_runtime::builder::kube::{BUILD_SCRIPT, NET_TRY_MS, NET_WAIT_MS};
use std::process::Command;
use std::time::{Duration, Instant};

/// Runs the program with `port` of 127.0.0.1 as the Kubernetes API. After the wait it makes its
/// work folder, here one that cannot be made: that error says that the program went on.
fn program(script: &str, port: u16) -> (String, Duration) {
    let script = script.replace("/work/app", "/nonexistent/app");
    let t = Instant::now();
    let o = Command::new("node")
        .args(["-e", &script])
        .env("KUBERNETES_SERVICE_HOST", "127.0.0.1")
        .env("KUBERNETES_SERVICE_PORT", port.to_string())
        .env("RUUM_BUILD_CHANNEL", "https://127.0.0.1:1/v1/builds/b")
        .output()
        .expect("node (setup.sh of the build server, or the CI image)");
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    (String::from_utf8_lossy(&o.stderr).into_owned(), t.elapsed())
}

/// A listener that never accepts, with a queue for `backlog` + 1 connections: the first tries
/// connect (no policy yet), and once the queue is full the kernel drops each SYN (the policy
/// holds).
fn open_then_silent(backlog: u32) -> tokio::net::TcpListener {
    let s = tokio::net::TcpSocket::new_v4().unwrap();
    s.bind(([127, 0, 0, 1], 0).into()).unwrap();
    s.listen(backlog).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_build_waits_until_the_network_policies_hold() {
    let l = open_then_silent(2);
    let port = l.local_addr().unwrap().port();
    let (err, took) = tokio::task::spawn_blocking(move || program(BUILD_SCRIPT, port))
        .await
        .unwrap();
    assert!(err.contains("the network policies hold"), "{err}");
    // It went on afterwards.
    assert!(err.contains("/nonexistent/app"), "{err}");
    assert!(took >= Duration::from_millis(NET_TRY_MS), "{took:?}");
    // The open tries before it: they wait in the queue.
    let mut open = 0;
    while let Ok(Ok(_)) = tokio::time::timeout(Duration::from_millis(200), l.accept()).await {
        open += 1;
    }
    assert!(open >= 2, "the program went on at an open path ({open})");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_build_without_network_policies_runs_nothing() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let accepts = tokio::spawn(async move { while l.accept().await.is_ok() {} });
    // The same program with a shorter wait; the numbers of the text are the constants.
    assert!(BUILD_SCRIPT.contains(&format!("done(true), {NET_TRY_MS})")));
    let wait = format!("Date.now() + {NET_WAIT_MS};");
    assert_eq!(BUILD_SCRIPT.matches(&wait).count(), 1);
    let script = BUILD_SCRIPT.replace(&wait, "Date.now() + 1000;");
    let (err, _) = tokio::task::spawn_blocking(move || program(&script, port))
        .await
        .unwrap();
    accepts.abort();
    assert!(err.contains("the network policies do not hold"), "{err}");
    assert!(
        !err.contains("/nonexistent/app"),
        "the program went on: {err}"
    );
}
