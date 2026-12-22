//! The fixed program of a build pod waits until the network policies hold for its pod before it
//! fetches or runs anything (card SBX-2, N-1). It runs here with the host's Node.js (Linux; CI and
//! the build server have it) and local ports in the place of the Kubernetes API, the pod's node
//! and the build channel. A port is open (it accepts), refuses (no listener) or is silent (a
//! listener with a full queue: the kernel drops each new SYN, as the policy agent does).
#![cfg(target_os = "linux")]

use ruum_runtime::builder::kube::{BUILD_SCRIPT, NET_TRY_MS, NET_WAIT_MS};
use std::process::Command;
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpSocket, TcpStream};

/// The program's text with `from` replaced, which it holds once.
fn with(script: &str, from: &str, to: &str) -> String {
    assert_eq!(script.matches(from).count(), 1, "{from}");
    script.replace(from, to)
}

/// Runs the program; `node` are the ports it tries at its node. After the wait it makes its work
/// folder, here one that cannot be made: that error says that the program went on.
async fn program(wait_ms: u64, api: u16, node: [u16; 2], channel: u16) -> (String, Duration) {
    let route = std::env::temp_dir().join(format!("ruum-route-{}", uuid::Uuid::now_v7().simple()));
    std::fs::write(
        &route,
        "Iface\tDestination\tGateway \tFlags\nlo\t0000FEA9\t00000000\t0001\nlo\t00000000\t0100007F\t0003\n",
    )
    .unwrap();
    assert!(BUILD_SCRIPT.contains(&format!("done('silent'), {NET_TRY_MS})")));
    let s = with(
        BUILD_SCRIPT,
        &format!("Date.now() + {NET_WAIT_MS};"),
        &format!("Date.now() + {wait_ms};"),
    );
    let s = with(&s, "/proc/net/route", route.to_str().unwrap());
    let s = with(&s, "[10250, 1]", &format!("{node:?}"));
    let s = s.replace("/work/app", "/nonexistent/app");
    tokio::task::spawn_blocking(move || {
        let t = Instant::now();
        let o = Command::new("node")
            .args(["-e", &s])
            .env("KUBERNETES_SERVICE_HOST", "127.0.0.1")
            .env("KUBERNETES_SERVICE_PORT", api.to_string())
            .env(
                "RUUM_BUILD_CHANNEL",
                format!("https://127.0.0.1:{channel}/v1/builds/b"),
            )
            .output()
            .expect("node (setup.sh of the build server, or the CI image)");
        let _ = std::fs::remove_file(&route);
        assert_eq!(o.status.code(), Some(1), "{o:?}");
        (String::from_utf8_lossy(&o.stderr).into_owned(), t.elapsed())
    })
    .await
    .unwrap()
}

fn went_on(err: &str) -> bool {
    err.contains("/nonexistent/app")
}

fn listener(backlog: u32) -> (TcpListener, u16) {
    let s = TcpSocket::new_v4().unwrap();
    s.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let l = s.listen(backlog).unwrap();
    let port = l.local_addr().unwrap().port();
    (l, port)
}

/// A silent port, while the values live.
async fn silent() -> (TcpListener, Vec<TcpStream>, u16) {
    let (l, port) = listener(1);
    let mut fill = Vec::new();
    while let Ok(c) = tokio::time::timeout(
        Duration::from_millis(300),
        TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    {
        fill.push(c.unwrap());
        assert!(fill.len() < 16, "the queue does not fill");
    }
    (l, fill, port)
}

/// An open port.
async fn open() -> u16 {
    let (l, port) = listener(64);
    tokio::spawn(async move { while l.accept().await.is_ok() {} });
    port
}

/// The policies start to hold while the program waits: the API takes the first connections (they
/// fill its queue of three), then it is silent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_build_waits_until_the_network_policies_hold() {
    let (api, api_port) = listener(2);
    let (kubelet, none, channel) = (silent().await, silent().await, open().await);
    let (err, took) = program(20_000, api_port, [kubelet.2, none.2], channel).await;
    assert!(err.contains("the network policies hold"), "{err}");
    assert!(went_on(&err), "{err}");
    assert!(took >= Duration::from_millis(3 * NET_TRY_MS), "{took:?}");
    // The tries while the path was open: they wait in the queue.
    let mut first = 0;
    while let Ok(Ok(_)) = tokio::time::timeout(Duration::from_millis(200), api.accept()).await {
        first += 1;
    }
    assert!(first >= 2, "the API was open for {first} tries only");
}

/// Kimi round 5: an API server that is silent for another reason (here a full queue) is no proof
/// of a policy: the node still answers, so nothing is fetched or run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_silent_api_alone_does_not_start_a_build() {
    let (api, kubelet, channel) = (silent().await, silent().await, open().await);
    // A port without a listener: bound, so no other test gets it.
    let none = TcpSocket::new_v4().unwrap();
    none.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let port = none.local_addr().unwrap().port();
    let (err, _) = program(7000, api.2, [kubelet.2, port], channel).await;
    assert!(err.contains("the network policies do not hold"), "{err}");
    assert!(!went_on(&err), "{err}");
}

/// A pod whose whole network is silent proves no policy either: the channel must answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_silent_network_does_not_start_a_build() {
    let (api, kubelet, none, channel) = (
        silent().await,
        silent().await,
        silent().await,
        silent().await,
    );
    let (err, _) = program(7000, api.2, [kubelet.2, none.2], channel.2).await;
    assert!(err.contains("the network policies do not hold"), "{err}");
    assert!(!went_on(&err), "{err}");
}
