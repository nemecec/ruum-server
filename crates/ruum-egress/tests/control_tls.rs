//! The TLS control listener (card EGRESS-1, backlog I6-2): the running proxy with certificates
//! from the script that staging uses (`deploy/staging/egress-control-certs.sh`, needs `openssl`).
//! Linux only (loopback source addresses other than 127.0.0.1).
#![cfg(target_os = "linux")]

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use ruum_egress::api::ProxyStatus;
use ruum_egress::config::{Config, ControlAddr};
use ruum_egress::conformance::{
    SOURCE_A, TEST_DENY, TOKEN, TempDir, credential_digest, http_request, identity,
};
use ruum_egress::proxy::MemoryLog;
use ruum_egress::resolver::FakeResolver;
use ruum_egress::{Options, Running, start};
use tokio::net::{TcpSocket, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use tokio_rustls::rustls::{self, ClientConfig, RootCertStore};

fn certificates(dir: &Path) {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/staging/egress-control-certs.sh"
    );
    let done = std::process::Command::new("bash")
        .arg(script)
        .arg(dir)
        .status();
    assert!(done.unwrap().success(), "egress-control-certs.sh");
}

async fn proxy(dir: &Path) -> (Running, SocketAddr) {
    let file = |n: &str| dir.join(n).display().to_string();
    std::fs::write(dir.join("token"), TOKEN).unwrap();
    let vars = [
        ("RUUM_EGRESS_LISTEN", "127.0.0.1:0".to_owned()),
        ("RUUM_EGRESS_CONTROL", "tls://127.0.0.1:0".to_owned()),
        ("RUUM_EGRESS_CONTROL_TOKEN_FILE", file("token")),
        ("RUUM_EGRESS_CONTROL_CERT_FILE", file("proxy.pem")),
        ("RUUM_EGRESS_CONTROL_KEY_FILE", file("proxy.pem")),
        ("RUUM_EGRESS_CONTROL_CLIENT_CA_FILE", file("ca.pem")),
        ("EGRESS_DENY", TEST_DENY.to_owned()),
    ];
    let get = |n: &str| vars.iter().find(|(k, _)| *k == n).map(|(_, v)| v.clone());
    // Port 0 on both is two different ports, which the check of the addresses cannot know.
    let mut config = Config::from_vars(|n| match n {
        "RUUM_EGRESS_LISTEN" => Some("127.0.0.1:1".to_owned()),
        "RUUM_EGRESS_CONTROL" => Some("tls://127.0.0.1:2".to_owned()),
        n => get(n),
    })
    .unwrap();
    config.listen.set_port(0);
    config.control = ControlAddr::Tls("127.0.0.1:0".parse().unwrap());
    let opts = Options::new(
        Arc::new(FakeResolver::new()),
        Arc::new(MemoryLog::default()),
    );
    let running = start(config, opts).await.unwrap();
    let ControlAddr::Tls(control) = running.control else {
        panic!("not a TLS listener");
    };
    (running, control)
}

/// A TLS connection to the control listener that trusts `ca` and shows `client`'s certificate.
async fn tls(
    stream: TcpStream,
    ca: &Path,
    client: Option<&Path>,
) -> std::io::Result<TlsStream<TcpStream>> {
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_file(ca).unwrap())
        .unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let b = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots);
    let config = match client {
        None => b.with_no_client_auth(),
        Some(p) => b
            .with_client_auth_cert(
                vec![CertificateDer::from_pem_file(p).unwrap()],
                PrivateKeyDer::from_pem_file(p).unwrap(),
            )
            .unwrap(),
    };
    let name = ServerName::try_from("ruum-egress-control").unwrap();
    TlsConnector::from(Arc::new(config))
        .connect(name, stream)
        .await
}

/// The status of `GET /v1/status` over TLS; `None` when the connection is refused. (With TLS 1.3
/// a client learns only at its first read that its certificate was refused.)
async fn status(control: SocketAddr, ca: &Path, client: Option<&Path>, token: &str) -> Option<u16> {
    let s = tls(TcpStream::connect(control).await.unwrap(), ca, client)
        .await
        .ok()?;
    let (status, _) = http_request(s, "GET", "/v1/status", Some(token), None).await;
    (status != 0).then_some(status)
}

#[tokio::test]
async fn only_the_server_reaches_the_control_port() {
    let (dir, other) = (TempDir::new(), TempDir::new());
    certificates(&dir.path);
    certificates(&other.path);
    let (running, control) = proxy(&dir.path).await;
    let ca = dir.path.join("ca.pem");
    let client = dir.path.join("client.pem");
    assert_eq!(status(control, &ca, Some(&client), TOKEN).await, Some(200));
    // The token is still needed.
    let wrong = "x".repeat(40);
    assert_eq!(status(control, &ca, Some(&client), &wrong).await, Some(401));
    // No certificate, one of another authority, and the proxy's own (not a client's).
    for bad in [
        None,
        Some(other.path.join("client.pem")),
        Some(dir.path.join("proxy.pem")),
    ] {
        let got = status(control, &ca, bad.as_deref(), TOKEN).await;
        assert_eq!(got, None, "{bad:?}");
    }
    // The client refuses a proxy of another authority.
    let foreign = other.path.join("ca.pem");
    assert_eq!(status(control, &foreign, Some(&client), TOKEN).await, None);
    // Plain HTTP gets nothing.
    let s = TcpStream::connect(control).await.unwrap();
    assert_eq!(
        http_request(s, "GET", "/v1/status", Some(TOKEN), None)
            .await
            .0,
        0
    );
    running.abort();
}

#[tokio::test]
async fn registrations_on_the_control_port_are_a_pods() {
    let dir = TempDir::new();
    certificates(&dir.path);
    let (running, control) = proxy(&dir.path).await;
    let (ca, client) = (dir.path.join("ca.pem"), dir.path.join("client.pem"));
    let call = |method: &'static str, path: String, body: Option<serde_json::Value>| {
        let (ca, client) = (ca.clone(), client.clone());
        async move {
            let s = TcpStream::connect(control).await.unwrap();
            let s = tls(s, &ca, Some(&client)).await.unwrap();
            http_request(s, method, &path, Some(TOKEN), body.map(|b| b.to_string())).await
        }
    };
    let full = serde_json::json!({
        "subnet": format!("{SOURCE_A}/32"),
        "identity": identity(1),
        "credential_sha256": credential_digest("c"),
        "lease_secs": 60,
    });
    let path = || "/v1/networks/pod-1".to_owned();
    for missing in ["credential_sha256", "lease_secs"] {
        let mut body = full.clone();
        body.as_object_mut().unwrap().remove(missing);
        assert_eq!(call("PUT", path(), Some(body)).await.0, 400, "{missing}");
    }
    assert_eq!(call("PUT", path(), Some(full)).await.0, 204);
    assert_eq!(call("DELETE", path(), None).await.0, 400, "no tenant");
    let (_, body) = call("GET", "/v1/status".to_owned(), None).await;
    let s: ProxyStatus = serde_json::from_str(&body).unwrap();
    assert_eq!(s.networks, 1);
    // A registered app does not reach the port, not even with the server's certificate.
    let sock = TcpSocket::new_v4().unwrap();
    sock.bind(SocketAddr::new(SOURCE_A, 0)).unwrap();
    let s = sock.connect(control).await.unwrap();
    assert!(
        tls(s, &ca, Some(&client)).await.is_err(),
        "an app's address"
    );
    let of = format!("/v1/networks/pod-1?tenant={}", identity(1).tenant);
    assert_eq!(call("DELETE", of, None).await.0, 204);
    running.abort();
}
