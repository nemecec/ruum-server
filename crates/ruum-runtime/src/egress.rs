//! The driver's side of the seam with the egress proxy (card R-2e): the proxy finds the app of a
//! connection by the network it came from, so the driver registers each app network (its
//! subnet and the workload identity) when it attaches the proxy to it, and unregisters it before
//! it removes the network.

use async_trait::async_trait;
use ruum_core::runtime::{Environment, RuntimeError, SecretValue, WorkloadIdentity};
use ruum_core::usage::runtime::{EgressBatch, EgressHour, EgressUsage};
use ruum_core::{NodeId, TenantId};
use ruum_egress::api;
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
    /// The app's `egress.allow` list. `None`: every host passes the allow step (the address
    /// rules still apply); `Some(vec![])` would let no host pass. The spec has no such field
    /// yet (a trait gap reported by R-2a), so the driver registers `None`.
    pub allow: Option<Vec<String>>,
}

/// Registers app networks with the egress proxy.
#[async_trait]
pub trait EgressRegistry: Send + Sync {
    /// Called after the proxy container joined the network, before any app container starts
    /// on it.
    async fn register(&self, network: &EgressNetwork) -> Result<(), RuntimeError>;
    /// Called before the proxy leaves the network and the network is removed.
    async fn unregister(&self, network: &str) -> Result<(), RuntimeError>;
}

/// The registry for a driver without an egress proxy (and for specs without the egress route,
/// which the driver never registers).
pub struct NoEgress;

#[async_trait]
impl EgressRegistry for NoEgress {
    async fn register(&self, _network: &EgressNetwork) -> Result<(), RuntimeError> {
        Ok(())
    }
    async fn unregister(&self, _network: &str) -> Result<(), RuntimeError> {
        Ok(())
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

fn unavailable(what: &str, e: impl std::fmt::Display) -> RuntimeError {
    RuntimeError::Unavailable {
        reason: format!("the egress proxy {what}: {e}"),
    }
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
        let body = api::NetworkRegistration {
            subnet: n.subnet.clone(),
            identity: proxy_identity(&n.identity),
            allow: n.allow.clone(),
            limits: None,
        };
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

    async fn unregister(&self, network: &str) -> Result<(), RuntimeError> {
        let r = self
            .client
            .delete(self.url(network))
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

/// The byte counters of the proxy (`POST /v1/usage/batches`, card I-8). The proxy knows the
/// workload from its network registration, never from anything the app sends. Both directions
/// count.
#[async_trait]
impl EgressUsage for HttpEgressRegistry {
    async fn next(&self, stored: Option<Uuid>) -> ruum_core::Result<EgressBatch> {
        let failed = |e: reqwest::Error| {
            ruum_core::Error::Internal(format!("egress usage: {}", e.without_url()))
        };
        let batch: api::UsageBatch = self
            .client
            .post(format!("{}{}", self.base, api::USAGE_BATCHES_PATH))
            .bearer_auth(self.token.expose())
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
