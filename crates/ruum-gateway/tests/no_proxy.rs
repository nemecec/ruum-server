//! The gateway's static file clients (`HttpSiteFiles`) never go through a proxy of the
//! environment (backlog S-84): the core link lookup returns signed URLs that act as bearer
//! secrets for 60 seconds, and the object reader sends those signed URLs.
//!
//! Follows the child-process pattern of `crates/ruum-runtime-api/tests/no_proxy.rs` (the
//! workspace forbids `unsafe`, so the child process carries the proxy environment variables).

use ruum_core::identity::app_sign_in::wire::{StaticFileLink, StaticFileQuery};
use ruum_core::{NodeId, TenantId};
use ruum_gateway::static_files::{HttpSiteFiles, SiteFiles};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

const CHILD: &str = "child_static_file_clients_reach_servers_directly";

#[test]
fn static_file_clients_never_use_a_proxy_of_the_environment() {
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

async fn one_shot_server(response: &'static [u8]) -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake server");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let task = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.expect("accept");
        let mut buf = vec![0u8; 16 * 1024];
        let n = s.read(&mut buf).await.expect("read");
        let _ = s.write_all(response).await;
        String::from_utf8_lossy(&buf[..n]).to_string()
    });
    (base, task)
}

#[tokio::test]
#[ignore = "the child of static_file_clients_never_use_a_proxy_of_the_environment"]
async fn child_static_file_clients_reach_servers_directly() {
    let timeout = Duration::from_secs(10);

    // 1. Core link lookup (`reqwest` client with `.no_proxy()`).
    let (core_base, core_server) = one_shot_server(
        b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
    )
    .await;
    let files = HttpSiteFiles::new(&core_base).expect("static files client");
    let _ = files
        .link(&StaticFileQuery {
            tenant_id: TenantId::new(),
            app_id: NodeId::new(),
            deployment_id: Uuid::now_v7(),
            path: "index.html".into(),
            navigation: false,
        })
        .await;
    let req = tokio::time::timeout(timeout, core_server)
        .await
        .expect("core link server got no direct request (went to proxy)")
        .expect("fake core");
    assert!(
        req.starts_with("POST /internal/gateway/v1/static/file "),
        "{req}"
    );

    // 2. Object store fetch (hyper client with no environment proxy).
    let (obj_base, obj_server) =
        one_shot_server(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nhi")
            .await;
    let _ = files
        .open(&StaticFileLink {
            hash: "0".repeat(64),
            size: 2,
            media_type: "text/plain".into(),
            url: format!("{obj_base}/obj?sig=secret"),
        })
        .await;
    let req = tokio::time::timeout(timeout, obj_server)
        .await
        .expect("object server got no direct request (went to proxy)")
        .expect("fake object server");
    assert!(req.starts_with("GET /obj?sig=secret "), "{req}");
}
