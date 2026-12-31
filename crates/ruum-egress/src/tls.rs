//! The control listener on a pod network (backlog I6-2, option b): TLS 1.3 with a certificate on
//! both sides, from an authority that only the two of them know. The network policy lets only
//! ruum-server reach the port; the certificate holds also when a policy is wrong.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc};
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::server::WebPkiClientVerifier;
use tokio_rustls::rustls::{self, RootCertStore, ServerConfig};
use tokio_rustls::{TlsAcceptor, server::TlsStream};

use crate::addr::canonical;
use crate::policy::EgressPolicy;

/// Handshakes at once. ruum-server has a few connections per replica.
const HANDSHAKES: usize = 32;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// The identity of the control listener and the authority of its clients. `Debug` shows neither.
#[derive(Clone)]
pub struct ControlTls(Arc<ServerConfig>);

impl std::fmt::Debug for ControlTls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ControlTls(<redacted>)")
    }
}

impl ControlTls {
    /// Reads PEM files: the listener's certificate and key, and the certificate authority that a
    /// client's certificate must come from. An error names the file and the kind of failure.
    pub fn load(cert: &Path, key: &Path, client_ca: &Path) -> Result<ControlTls, String> {
        // The errors name the setting, not the path.
        let certs = |p: &Path, name: &str| {
            CertificateDer::pem_file_iter(p)
                .and_then(Iterator::collect::<Result<Vec<_>, _>>)
                .ok()
                .filter(|c| !c.is_empty())
                .ok_or_else(|| format!("the file of {name} holds no PEM certificate"))
        };
        let chain = certs(cert, "RUUM_EGRESS_CONTROL_CERT_FILE")?;
        let key = PrivateKeyDer::from_pem_file(key)
            .map_err(|_| "the file of RUUM_EGRESS_CONTROL_KEY_FILE holds no PEM private key")?;
        let mut roots = RootCertStore::empty();
        let ca = "RUUM_EGRESS_CONTROL_CLIENT_CA_FILE";
        for c in certs(client_ca, ca)? {
            roots.add(c).map_err(|e| format!("the file of {ca}: {e}"))?;
        }
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let clients =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
                .build()
                .map_err(|e| format!("the client authority: {e}"))?;
        let config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|e| e.to_string())?
            .with_client_cert_verifier(clients)
            .with_single_cert(chain, key)
            .map_err(|e| format!("the control certificate: {e}"))?;
        Ok(ControlTls(Arc::new(config)))
    }
}

/// The connections that finished their handshake, for `axum::serve`.
pub struct ControlListener {
    addr: SocketAddr,
    ready: mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)>,
    accepting: tokio::task::JoinHandle<()>,
}

impl ControlListener {
    pub async fn bind(
        addr: SocketAddr,
        tls: &ControlTls,
        policy: Arc<dyn EgressPolicy>,
    ) -> std::io::Result<ControlListener> {
        let listener = TcpListener::bind(addr).await?;
        let addr = listener.local_addr()?;
        let acceptor = TlsAcceptor::from(tls.0.clone());
        let (tx, ready) = mpsc::channel(HANDSHAKES);
        let accepting = tokio::spawn(accept(listener, acceptor, policy, tx));
        Ok(ControlListener {
            addr,
            ready,
            accepting,
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for ControlListener {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

async fn accept(
    listener: TcpListener,
    acceptor: TlsAcceptor,
    policy: Arc<dyn EgressPolicy>,
    tx: mpsc::Sender<(TlsStream<TcpStream>, SocketAddr)>,
) {
    let slots = Arc::new(Semaphore::new(HANDSHAKES));
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("egress control accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        // An app never talks to the control listener, whatever it holds.
        if policy.identify(canonical(peer.ip())).is_some() {
            tracing::warn!(target: "ruum::security", peer = %peer.ip(), "an app connected to the egress control listener");
            continue;
        }
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let (acceptor, tx) = (acceptor.clone(), tx.clone());
        tokio::spawn(async move {
            let _slot = slot;
            match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                Ok(Ok(s)) => {
                    let _ = tx.send((s, peer)).await;
                }
                Ok(Err(e)) => {
                    tracing::warn!(target: "ruum::security", peer = %peer.ip(), "an egress control handshake failed: {e}");
                }
                Err(_) => {}
            }
        });
    }
}

impl axum::serve::Listener for ControlListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.ready.recv().await {
            Some(x) => x,
            // Only when the accept task ended, which happens with this listener.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(self.addr)
    }
}
