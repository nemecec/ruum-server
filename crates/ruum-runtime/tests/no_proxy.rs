//! The builder's mirror of the base image never uses a proxy of the environment (backlog S-81,
//! T-563).
//!
//! Follows the child-process pattern of `crates/ruum-core/tests/no_proxy.rs` (the workspace
//! forbids `unsafe`, so a test cannot set `HTTP_PROXY` in its own process): the child checks that
//! each request reached its fake server directly, the parent that the proxy got no connection.

use ruum_runtime::builder::kube::{ChannelTls, KubeBuilder, KubeBuilderConfig};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const CHILD: &str = "child_the_mirror_reaches_its_servers_directly";

#[test]
fn the_mirror_of_the_base_image_never_uses_a_proxy_of_the_environment() {
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").expect("bind the proxy");
    proxy.set_nonblocking(true).expect("non-blocking");
    let addr = format!("http://{}", proxy.local_addr().expect("addr"));
    let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            CHILD,
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("HTTP_PROXY", &addr)
        .env("http_proxy", &addr)
        .env("HTTPS_PROXY", &addr)
        .env("https_proxy", &addr)
        .env("ALL_PROXY", &addr)
        .env("all_proxy", &addr)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .output()
        .expect("run the child");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("1 passed"), "the child did not run: {text}");
    match proxy.accept() {
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
        Ok(_) => panic!("the proxy of the environment got a connection"),
        Err(e) => panic!("the proxy listener failed: {e}"),
    }
}

/// A server on loopback that gives each of `answers` to one connection and returns the heads of
/// the requests.
async fn server(answers: Vec<String>) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake server");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let task = tokio::spawn(async move {
        let mut heads = Vec::new();
        for a in answers {
            let (mut s, _) = listener.accept().await.expect("accept");
            let mut buf = vec![0u8; 16 * 1024];
            let n = s.read(&mut buf).await.expect("read");
            s.write_all(a.as_bytes()).await.expect("write");
            heads.push(String::from_utf8_lossy(&buf[..n]).to_string());
        }
        heads
    });
    (base, task)
}

fn answer(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[tokio::test]
#[ignore = "the child of the_mirror_of_the_base_image_never_uses_a_proxy_of_the_environment"]
async fn child_the_mirror_reaches_its_servers_directly() {
    // The cluster registry does not have the base image; the hub gives a token, then no manifest.
    let (registry, _registry) = server(vec![answer("404 Not Found", "")]).await;
    let (hub, asked) = server(vec![
        answer("200 OK", r#"{"token":"test-token"}"#),
        answer("500 Internal Server Error", ""),
    ])
    .await;
    let cfg = KubeBuilderConfig::new(
        "http://127.0.0.1:9",
        "registry.test:5000",
        &registry,
        "127.0.0.1",
        8092,
        ChannelTls {
            cert_der: vec![0x30, 0x03, 0x02, 0x01, 0x01],
            pin: format!("sha256:{}", "1".repeat(64)),
        },
    );
    let builder = KubeBuilder::new(
        cfg,
        Arc::new(ruum_core::runtime::MemoryUsage::new()),
        Arc::new(ruum_runtime::NoEgress),
    )
    .expect("builder");
    builder
        .mirror_base(&hub, &format!("{hub}/token"))
        .await
        .expect_err("the hub gives no manifest");
    let heads = tokio::time::timeout(Duration::from_secs(10), asked)
        .await
        .expect("the hub got no direct request (went to proxy)")
        .expect("fake hub");
    assert!(heads[0].starts_with("GET /token?service="), "{heads:?}");
    assert!(
        heads[1].starts_with("GET /v2/library/node/manifests/sha256:"),
        "{heads:?}"
    );
}
