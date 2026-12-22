//! The driver's side of the seam with the egress proxy (card R-2e): the proxy finds the app of a
//! connection by the network it came from, so the driver registers each app network (its
//! subnet and the workload identity) when it attaches the proxy to it, and unregisters it before
//! it removes the network. On Kubernetes a network is one pod's address, which another pod can
//! get at once, so a registration there has a credential and a lease (backlog I6-17, S-86).

use async_trait::async_trait;
use ruum_core::ids::{NodeId, TenantId};
use ruum_core::runtime::{Environment, RuntimeError, SecretValue, WorkloadIdentity};
use ruum_core::usage::runtime::{EgressBatch, EgressHour, EgressUsage};
use ruum_egress::api;
use sha2::{Digest, Sha256};
use std::time::Duration;
use uuid::Uuid;

/// One app network as the egress proxy sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EgressNetwork {
    /// The Docker network ID (the registration key).
    pub network: String,
    /// The network's IPv4 subnet (CIDR), read back from the engine.
    pub subnet: String,
    /// The identity of the instance that created the network. A network holds the instances of
    /// one app and environment, so tenant, app and environment are the same for all of them.
    pub identity: WorkloadIdentity,
    /// The app's `egress.allow` list (`WorkloadSpec::egress_allow`), or the package registry of
    /// a build. `None`: every host passes the allow step (the address rules still apply);
    /// `Some(vec![])` lets no host pass.
    pub allow: Option<Vec<String>>,
    /// The credential of a pod's address on Kubernetes (backlog I6-17). `None`: a Docker
    /// network, which only its own containers join.
    pub credential: Option<EgressCredential>,
}

/// What a pod shows the egress proxy besides its address: the address goes to another pod as
/// soon as this one ends. The proxy gets only the SHA-256; the pod gets the value inside its
/// proxy address ([`EgressCredential::proxy_url`]).
#[derive(Clone, PartialEq, Eq)]
pub struct EgressCredential(String);

impl std::fmt::Debug for EgressCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EgressCredential(<hidden>)")
    }
}

impl EgressCredential {
    pub(crate) fn new(bytes: [u8; 32]) -> Self {
        Self(hex::encode(bytes))
    }

    /// A credential for one build or one test.
    pub fn random() -> Self {
        Self::new(rand::random())
    }

    /// `http://ruum:<credential>@<proxy>:<port>`.
    pub(crate) fn proxy_url(&self, proxy: &str, port: u16) -> String {
        format!("http://{}:{}@{proxy}:{port}", api::CREDENTIAL_USER, self.0)
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }

    /// `text` without the credential, also as npm and Node.js write it into a header.
    pub(crate) fn redact(&self, text: &[u8]) -> Vec<u8> {
        use base64::Engine;
        let basic = base64::engine::general_purpose::STANDARD.encode(format!(
            "{}:{}",
            api::CREDENTIAL_USER,
            self.0
        ));
        let mut out = text.to_vec();
        for secret in [self.0.as_bytes(), basic.as_bytes()] {
            let mut clean = Vec::with_capacity(out.len());
            let mut rest = out.as_slice();
            while let Some(at) = rest.windows(secret.len()).position(|w| w == secret) {
                clean.extend_from_slice(&rest[..at]);
                clean.extend_from_slice(b"<hidden secret>");
                rest = &rest[at + secret.len()..];
            }
            clean.extend_from_slice(rest);
            out = clean;
        }
        out
    }

    pub fn sha256(&self) -> String {
        hex::encode(Sha256::digest(self.0.as_bytes()))
    }
}

/// How long a pod's registration lives without a renewal: a few times the drivers' renewal
/// interval (`KubeConfig::reregister_every`, 60 s; the builder's poll), so a proxy or a server
/// that is away for a moment ends nobody's internet, and a registration that nobody knows of
/// goes away by itself (backlog S-86, I613-14).
pub const EGRESS_LEASE: Duration = Duration::from_secs(240);

/// Registers app networks with the egress proxy.
#[async_trait]
pub trait EgressRegistry: Send + Sync {
    /// Called after the proxy container joined the network, before any app container starts
    /// on it.
    async fn register(&self, network: &EgressNetwork) -> Result<(), RuntimeError>;
    /// Called before the proxy leaves the network and the network is removed. With a `tenant`
    /// the proxy removes only that tenant's registration (backlog S-102).
    async fn unregister(&self, network: &str, tenant: Option<TenantId>)
    -> Result<(), RuntimeError>;

    /// Whether registrations reach a proxy, so a registered workload can use the internet.
    fn connected(&self) -> bool {
        true
    }

    /// Whether a proxy started since the last call (or this is the first one): it knows no
    /// registration, so the caller registers everything again.
    async fn restarted(&self) -> bool {
        false
    }
}

/// The registry for a driver without an egress proxy (and for specs without the egress route,
/// which the driver never registers).
pub struct NoEgress;

#[async_trait]
impl EgressRegistry for NoEgress {
    async fn register(&self, _network: &EgressNetwork) -> Result<(), RuntimeError> {
        Ok(())
    }
    async fn unregister(&self, _: &str, _: Option<TenantId>) -> Result<(), RuntimeError> {
        Ok(())
    }
    fn connected(&self) -> bool {
        false
    }
}

/// The registry that calls the proxy's control listener (R-2e, `ruum_egress::api`):
/// `PUT /v1/networks/{id}` with a [`api::NetworkRegistration`] and `DELETE /v1/networks/{id}`,
/// with the shared control token as a bearer token. The control listener is a Unix socket on a
/// volume only the server mounts (`unix:/path`), or an `http://` address for tests.
pub struct HttpEgressRegistry {
    base: String,
    token: SecretValue,
    client: reqwest::Client,
}

impl HttpEgressRegistry {
    /// `control` is `unix:/path/to/control.sock` or `http://host:port`; `token` the shared
    /// control token, read from its file by the caller.
    pub fn new(control: &str, token: SecretValue) -> Result<Self, RuntimeError> {
        let mut b = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .no_proxy();
        let base = if let Some(path) = control.strip_prefix("unix:") {
            b = b.unix_socket(std::path::PathBuf::from(path));
            "http://egress".to_owned()
        } else {
            control.trim_end_matches('/').to_owned()
        };
        let client = b.build().map_err(|e| RuntimeError::Internal {
            reason: format!("the egress control client: {e}"),
        })?;
        Ok(Self {
            base,
            token,
            client,
        })
    }

    fn url(&self, network: &str) -> String {
        format!("{}{}/{network}", self.base, api::NETWORKS_PATH)
    }
}

pub(crate) fn unavailable(what: &str, e: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::Unavailable {
        reason: format!("the egress proxy {what}: {e}"),
    }
}

/// The body of a registration.
pub(crate) fn registration(n: &EgressNetwork) -> api::NetworkRegistration {
    api::NetworkRegistration {
        subnet: n.subnet.clone(),
        identity: proxy_identity(&n.identity),
        allow: n.allow.clone(),
        limits: None,
        credential_sha256: n.credential.as_ref().map(EgressCredential::sha256),
        lease_secs: n.credential.as_ref().map(|_| EGRESS_LEASE.as_secs()),
    }
}

/// The query of a removal: the tenant whose registration may go.
pub(crate) fn removal_query(tenant: Option<TenantId>) -> String {
    tenant
        .map(|t| format!("?tenant={}", t.0))
        .unwrap_or_default()
}

/// The proxy's form of the identity (the same fields; R-2e does not depend on `ruum-core`).
pub(crate) fn proxy_identity(id: &WorkloadIdentity) -> api::WorkloadIdentity {
    api::WorkloadIdentity {
        tenant: id.tenant.0,
        app: id.app.0,
        deployment: id.deployment,
        environment: match id.environment {
            Environment::Live => api::Environment::Live,
            Environment::Preview => api::Environment::Preview,
        },
    }
}

#[async_trait]
impl EgressRegistry for HttpEgressRegistry {
    async fn register(&self, n: &EgressNetwork) -> Result<(), RuntimeError> {
        let body = registration(n);
        let r = self
            .client
            .put(self.url(&n.network))
            .bearer_auth(self.token.expose())
            .json(&body)
            .send()
            .await
            .map_err(|e| unavailable("registration failed", e.without_url()))?;
        if !r.status().is_success() {
            return Err(unavailable("refused the registration", r.status()));
        }
        Ok(())
    }

    async fn unregister(
        &self,
        network: &str,
        tenant: Option<TenantId>,
    ) -> Result<(), RuntimeError> {
        let r = self
            .client
            .delete(format!("{}{}", self.url(network), removal_query(tenant)))
            .bearer_auth(self.token.expose())
            .send()
            .await
            .map_err(|e| unavailable("unregistration failed", e.without_url()))?;
        if !r.status().is_success() && r.status() != reqwest::StatusCode::NOT_FOUND {
            return Err(unavailable("refused the unregistration", r.status()));
        }
        Ok(())
    }
}

/// The next batch of byte counters of a proxy (`POST /v1/usage/batches`, card I-8): `post` is the
/// request without its body. The proxy knows the workload from its network registration, never
/// from anything the app sends. Both directions count.
pub(crate) async fn next_batch(
    post: reqwest::RequestBuilder,
    stored: Option<Uuid>,
) -> ruum_core::Result<EgressBatch> {
    let failed = |e: reqwest::Error| {
        ruum_core::Error::Internal(format!("egress usage: {}", e.without_url()))
    };
    let batch: api::UsageBatch = post
        .json(&api::UsageBatchRequest { stored })
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(failed)?
        .json()
        .await
        .map_err(failed)?;
    let lost = batch.report.overflow;
    let lost = lost.bytes_up.saturating_add(lost.bytes_down);
    if lost > 0 {
        tracing::warn!(target: "ruum::usage", bytes = lost,
            "the egress proxy had no counter for some bytes; no space is charged for them");
    }
    let hours = batch.report.entries.into_iter().map(|e| EgressHour {
        identity: WorkloadIdentity {
            tenant: TenantId(e.identity.tenant),
            app: NodeId(e.identity.app),
            deployment: e.identity.deployment,
            environment: match e.identity.environment {
                api::Environment::Live => Environment::Live,
                api::Environment::Preview => Environment::Preview,
            },
        },
        hour: e.hour,
        bytes: i64::try_from(e.bytes_up.saturating_add(e.bytes_down)).unwrap_or(i64::MAX),
    });
    Ok(EgressBatch {
        id: batch.id,
        made_at: batch.made_at,
        hours: hours.collect(),
    })
}

#[async_trait]
impl EgressUsage for HttpEgressRegistry {
    async fn next(&self, stored: Option<Uuid>) -> ruum_core::Result<EgressBatch> {
        let post = self
            .client
            .post(format!("{}{}", self.base, api::USAGE_BATCHES_PATH))
            .bearer_auth(self.token.expose());
        next_batch(post, stored).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn reads_a_batch_of_the_proxy() {
        let proxy = MockServer::start().await;
        let id = WorkloadIdentity {
            tenant: TenantId::new(),
            app: NodeId::new(),
            deployment: Uuid::now_v7(),
            environment: Environment::Preview,
        };
        let hour = time::macros::datetime!(2026-12-01 10:00 UTC);
        let batch = api::UsageBatch {
            id: Uuid::now_v7(),
            made_at: hour,
            report: api::UsageReport {
                entries: vec![api::UsageEntry {
                    identity: proxy_identity(&id),
                    hour,
                    bytes_up: 5,
                    bytes_down: 7,
                    tunnels: 1,
                    denied: 3,
                }],
                overflow: api::ByteCounts::default(),
            },
        };
        let stored = Uuid::now_v7();
        Mock::given(method("POST"))
            .and(path("/v1/usage/batches"))
            .and(header("authorization", "Bearer control"))
            .and(body_json(serde_json::json!({ "stored": stored })))
            .respond_with(ResponseTemplate::new(200).set_body_json(&batch))
            .mount(&proxy)
            .await;
        let client = |token: &str| {
            HttpEgressRegistry::new(&proxy.uri(), SecretValue::new(token.to_owned())).unwrap()
        };
        let got = client("control").next(Some(stored)).await.unwrap();
        let want = EgressBatch {
            id: batch.id,
            made_at: hour,
            hours: vec![EgressHour {
                identity: id,
                hour,
                bytes: 12,
            }],
        };
        assert_eq!(got, want);
        // A refusal is an error, never "no bytes".
        assert!(client("wrong").next(Some(stored)).await.is_err());
    }
}
