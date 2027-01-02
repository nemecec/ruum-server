//! Core HTTP clients that carry credentials never honour proxy variables of the environment
//! (backlog S-81): SpiceDB (preshared key), the telemetry store (Collector bearer token),
//! OpenBao (Vault token), OIDC (authorization code, PKCE verifier, client secret) and the blob
//! store (the files of every tenant; backlog T-563).
//!
//! The workspace forbids `unsafe`, so a test cannot set `HTTP_PROXY` in its own process. Each
//! test runs this binary again as a child with `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY` set
//! and `NO_PROXY` removed. The child checks that its call reached the fake server directly; the
//! parent checks that the proxy got no connection.

use object_store::ObjectStoreExt as _;
use ruum_core::TenantId;
use ruum_core::authz::spicedb::{SpiceDbAuthz, SpiceDbConfig};
use ruum_core::blobs::object::S3Settings;
use ruum_core::identity::oidc::HttpOidcClient;
use ruum_core::identity::{OidcClient, OidcSettings};
use ruum_core::privacy::PseudonymKey;
use ruum_core::privacy::keys::{KeyWrapper, OpenBaoTransitWrapper};
use ruum_core::runtime::SecretValue;
use ruum_core::telemetry::TelemetryStore;
use ruum_core::telemetry::lgtm::{LgtmConfig, LgtmStore};
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const CHILD: &str = "child_core_clients_reach_their_servers_directly";

#[test]
fn core_credential_clients_never_use_a_proxy_of_the_environment() {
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

/// Spawns a one-shot HTTP server on loopback that replies 500 and returns the raw request head.
async fn one_shot_server() -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake server");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let task = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.expect("accept");
        let mut buf = vec![0u8; 16 * 1024];
        let n = s.read(&mut buf).await.expect("read");
        let _ = s
            .write_all(
                b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            )
            .await;
        String::from_utf8_lossy(&buf[..n]).to_string()
    });
    (base, task)
}

#[tokio::test]
#[ignore = "the child of core_credential_clients_never_use_a_proxy_of_the_environment"]
async fn child_core_clients_reach_their_servers_directly() {
    let timeout = Duration::from_secs(10);

    // 1. SpiceDB
    let (base, server) = one_shot_server().await;
    let spicedb = SpiceDbAuthz::new(SpiceDbConfig {
        http_url: base,
        preshared_key: "test-key".into(),
    })
    .expect("spicedb client");
    let _ = spicedb.read_schema().await;
    let req = tokio::time::timeout(timeout, server)
        .await
        .expect("spicedb got no direct request (went to proxy)")
        .expect("fake spicedb");
    assert!(req.starts_with("POST /v1/schema/read "), "{req}");

    // 2. Telemetry (LGTM)
    let (base, server) = one_shot_server().await;
    let lgtm = LgtmStore::new(LgtmConfig {
        collector_url: base.clone(),
        loki_url: base.clone(),
        mimir_url: base.clone(),
        tempo_url: base,
        collector_token: SecretValue::new("test-token"),
        timeout: Duration::from_secs(5),
    })
    .expect("lgtm client");
    let _ = lgtm.expire_logs(TenantId::new(), ruum_core::now()).await;
    let req = tokio::time::timeout(timeout, server)
        .await
        .expect("lgtm got no direct request (went to proxy)")
        .expect("fake lgtm");
    assert!(req.starts_with("POST /loki/api/v1/delete?"), "{req}");

    // 3. OpenBao transit wrapper
    let (base, server) = one_shot_server().await;
    let bao = OpenBaoTransitWrapper::new(&base, "test-vault-token".into(), "transit", "ruum")
        .expect("openbao client");
    let _ = bao
        .wrap_for(
            TenantId::new(),
            "test",
            &PseudonymKey::from_bytes([7u8; 32]),
        )
        .await;
    let req = tokio::time::timeout(timeout, server)
        .await
        .expect("openbao got no direct request (went to proxy)")
        .expect("fake openbao");
    assert!(req.starts_with("POST /v1/transit/encrypt/ruum "), "{req}");

    // 4. OIDC client
    let (base, server) = one_shot_server().await;
    let oidc = HttpOidcClient::new(
        OidcSettings {
            issuer: base,
            client_id: "ruum-web".into(),
            client_secret: Some("test-secret".into()),
            redirect_uri: "https://ruum.example/v1/auth/callback".into(),
            scopes: vec!["openid".into()],
            idp_ids: BTreeMap::new(),
        },
        None,
    )
    .expect("oidc client");
    let _ = oidc.start_login(None, None, None).await;
    let req = tokio::time::timeout(timeout, server)
        .await
        .expect("oidc got no direct request (went to proxy)")
        .expect("fake oidc");
    assert!(
        req.starts_with("GET /.well-known/openid-configuration "),
        "{req}"
    );

    // 5. The blob store: an address, and a name.
    for host in ["127.0.0.1", "localhost"] {
        let (base, server) = one_shot_server().await;
        let store = S3Settings {
            endpoint: Some(base.replace("127.0.0.1", host)),
            region: "garage".into(),
            bucket: "test-bucket".into(),
            access_key_id: "test-id".into(),
            secret_access_key: "test-secret".into(),
            force_path_style: true,
        }
        .build()
        .expect("blob store client");
        // The client tries an error again; only the first request matters here.
        let read = tokio::spawn(async move {
            let _ = store.get(&object_store::path::Path::from("a/b")).await;
        });
        let req = tokio::time::timeout(timeout, server)
            .await
            .expect("the blob store got no direct request (went to proxy)")
            .expect("fake blob store");
        read.abort();
        assert!(req.starts_with("GET /test-bucket/a/b "), "{req}");
    }
}
