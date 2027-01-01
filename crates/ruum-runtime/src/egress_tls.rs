//! [`TlsEgressRegistry`]: the control listener of the egress proxies on the cluster network
//! (card EGRESS-1, backlog I6-2), TLS with a certificate on both sides and the control token.

use crate::egress::{
    EgressNetwork, EgressRegistry, next_batch, registration, removal_query, unavailable,
};
use async_trait::async_trait;
use ruum_core::ids::TenantId;
use ruum_core::runtime::{RuntimeError, SecretValue};
use ruum_core::usage::runtime::{EgressBatch, EgressProxies, EgressUsage};
use ruum_egress::api;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

/// The name in the proxy's certificate (`deploy/staging/egress-control-certs.sh`).
const PROXY_NAME: &str = "ruum-egress-control";
/// One control call. The proxy answers from memory; a longer wait only holds up a start.
const CALL: Duration = Duration::from_secs(5);
const CONNECT: Duration = Duration::from_secs(2);
/// One batch of byte counters: up to 65,536 of them. Nobody waits for it.
const USAGE_CALL: Duration = Duration::from_secs(10);

/// Registers pods at **every** proxy behind a headless Service: each holds its registrations in
/// its own memory, and in a rollout two of them run.
pub struct TlsEgressRegistry {
    /// `host:port` of the headless Service, or several separated by commas.
    at: String,
    token: SecretValue,
    ca: reqwest::Certificate,
    identity: reqwest::Identity,
    /// Per proxy address: its client, and the instance it said it is ([`api::ProxyStatus`]).
    proxies: Mutex<HashMap<SocketAddr, Proxy>>,
}

#[derive(Clone)]
struct Proxy {
    client: reqwest::Client,
    instance: Option<Uuid>,
}

/// How one proxy answered.
enum Answer {
    Done,
    /// It could not be reached (a proxy that starts or ends).
    Away(String),
    Refused(String),
}

impl TlsEgressRegistry {
    /// `at` is `host:port` (or several, separated by commas); `ca` the PEM certificate of the control authority; `identity` the
    /// PEM certificate and key of this server.
    pub fn new(
        at: &str,
        token: SecretValue,
        ca: &[u8],
        identity: &[u8],
    ) -> Result<Self, RuntimeError> {
        let bad = |what: &str| RuntimeError::Internal {
            reason: format!("the egress control client: {what}"),
        };
        Ok(Self {
            at: at.to_owned(),
            token,
            ca: reqwest::Certificate::from_pem(ca)
                .map_err(|_| bad("the authority is no PEM certificate"))?,
            identity: reqwest::Identity::from_pem(identity)
                .map_err(|_| bad("the identity is no PEM certificate with its key"))?,
            proxies: Mutex::default(),
        })
    }

    fn client(&self, addr: SocketAddr) -> Result<reqwest::Client, RuntimeError> {
        reqwest::Client::builder()
            .timeout(CALL)
            .connect_timeout(CONNECT)
            .no_proxy()
            .https_only(true)
            .tls_certs_only([self.ca.clone()])
            .identity(self.identity.clone())
            .resolve(PROXY_NAME, addr)
            .build()
            .map_err(|e| RuntimeError::Internal {
                reason: format!("the egress control client: {e}"),
            })
    }

    /// The proxies as the Service names them now.
    async fn proxies(&self) -> Result<Vec<(SocketAddr, Proxy)>, RuntimeError> {
        let mut addrs: Vec<SocketAddr> = Vec::new();
        for at in self.at.split(',') {
            let found = tokio::time::timeout(CONNECT, tokio::net::lookup_host(at))
                .await
                .map_err(|_| unavailable("has no address", "the lookup took too long"))?
                .map_err(|e| unavailable("has no address", e))?;
            addrs.extend(found);
        }
        addrs.sort_unstable();
        addrs.dedup();
        if addrs.is_empty() {
            return Err(unavailable("has no address", "the lookup is empty"));
        }
        let mut known = self.proxies.lock().unwrap_or_else(|p| p.into_inner());
        known.retain(|a, _| addrs.contains(a));
        for a in &addrs {
            if !known.contains_key(a) {
                let client = self.client(*a)?;
                let instance = None;
                known.insert(*a, Proxy { client, instance });
            }
        }
        Ok(known.iter().map(|(a, p)| (*a, p.clone())).collect())
    }

    fn url(addr: SocketAddr, path: &str) -> String {
        format!("https://{PROXY_NAME}:{}{path}", addr.port())
    }

    /// What each proxy that answers says about itself.
    async fn statuses(
        &self,
        proxies: Vec<(SocketAddr, Proxy)>,
    ) -> Vec<(SocketAddr, Proxy, api::ProxyStatus)> {
        let asked = futures::future::join_all(proxies.into_iter().map(|(addr, p)| async move {
            let r = p
                .client
                .get(Self::url(addr, api::STATUS_PATH))
                // Every sweep waits for this one.
                .timeout(CONNECT)
                .bearer_auth(self.token.expose())
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .ok()?;
            let status = r.json::<api::ProxyStatus>().await.ok()?;
            Some((addr, p, status))
        }));
        asked.await.into_iter().flatten().collect()
    }

    fn usage(&self, addr: SocketAddr, p: Proxy) -> Arc<dyn EgressUsage> {
        Arc::new(ProxyUsage {
            client: p.client,
            url: Self::url(addr, api::USAGE_BATCHES_PATH),
            token: self.token.clone(),
        })
    }

    /// One call at every proxy. `Ok` when one took it and none refused it; `Unavailable` when none
    /// answered, `Internal` when one refused. A proxy that is away
    /// gets everything again once it answers ([`EgressRegistry::restarted`]).
    async fn all(
        &self,
        what: &str,
        call: impl Fn(&reqwest::Client, SocketAddr) -> reqwest::RequestBuilder,
        gone_is_done: bool,
    ) -> Result<(), RuntimeError> {
        let proxies = self.proxies().await?;
        let answers = futures::future::join_all(proxies.iter().map(|(addr, p)| {
            let request = call(&p.client, *addr).bearer_auth(self.token.expose());
            async move {
                match request.send().await {
                    Err(e) => Answer::Away(e.without_url().to_string()),
                    Ok(r) if r.status().is_success() => Answer::Done,
                    // The key is another tenant's: nothing of this caller is left there.
                    Ok(r) if gone_is_done && r.status() == reqwest::StatusCode::FORBIDDEN => {
                        Answer::Done
                    }
                    Ok(r) => Answer::Refused(r.status().to_string()),
                }
            }
        }))
        .await;
        let (mut done, mut away) = (false, None);
        for ((addr, _), a) in proxies.iter().zip(answers) {
            match a {
                Answer::Done => done = true,
                Answer::Refused(why) => {
                    return Err(RuntimeError::Internal {
                        reason: format!("the egress proxy {what}: {why}"),
                    });
                }
                Answer::Away(why) => {
                    let mut known = self.proxies.lock().unwrap_or_else(|p| p.into_inner());
                    if let Some(p) = known.get_mut(addr) {
                        p.instance = None;
                    }
                    away = Some(why);
                }
            }
        }
        match away {
            Some(why) if !done => Err(unavailable(what, why)),
            _ => Ok(()),
        }
    }
}

#[async_trait]
impl EgressRegistry for TlsEgressRegistry {
    async fn register(&self, n: &EgressNetwork) -> Result<(), RuntimeError> {
        let body = registration(n);
        let path = format!("{}/{}", api::NETWORKS_PATH, n.network);
        let put = |c: &reqwest::Client, a| c.put(Self::url(a, &path)).json(&body);
        self.all("did not take a registration", put, false).await
    }

    async fn unregister(
        &self,
        network: &str,
        tenant: Option<TenantId>,
    ) -> Result<(), RuntimeError> {
        let path = format!("{}/{network}{}", api::NETWORKS_PATH, removal_query(tenant));
        let delete = |c: &reqwest::Client, a| c.delete(Self::url(a, &path));
        self.all("did not remove a registration", delete, true)
            .await
    }

    async fn restarted(&self) -> bool {
        let Ok(proxies) = self.proxies().await else {
            return false;
        };
        let asked = self.statuses(proxies).await;
        let mut known = self.proxies.lock().unwrap_or_else(|p| p.into_inner());
        let mut new = false;
        for (addr, _, status) in asked {
            let instance = status.instance;
            if let Some(p) = known.get_mut(&addr)
                && p.instance.replace(instance) != Some(instance)
            {
                new = true;
            }
        }
        new
    }
}

/// The byte counters of one proxy (card I-8).
struct ProxyUsage {
    client: reqwest::Client,
    url: String,
    token: SecretValue,
}

#[async_trait]
impl EgressUsage for ProxyUsage {
    async fn next(&self, stored: Option<Uuid>) -> ruum_core::Result<EgressBatch> {
        let post = self
            .client
            .post(&self.url)
            .timeout(USAGE_CALL)
            .bearer_auth(self.token.expose());
        next_batch(post, stored).await
    }
}

#[async_trait]
impl EgressProxies for TlsEgressRegistry {
    async fn proxies(&self) -> ruum_core::Result<Vec<Arc<dyn EgressUsage>>> {
        let found = TlsEgressRegistry::proxies(self)
            .await
            .map_err(|e| ruum_core::Error::Internal(format!("egress usage: {e}")))?;
        Ok(found.into_iter().map(|(a, p)| self.usage(a, p)).collect())
    }

    async fn stopping(&self) -> ruum_core::Result<Vec<Arc<dyn EgressUsage>>> {
        let found = TlsEgressRegistry::proxies(self)
            .await
            .map_err(|e| ruum_core::Error::Internal(format!("egress usage: {e}")))?;
        let asked = self.statuses(found).await.into_iter();
        let ends = asked.filter(|(_, _, status)| status.stopping);
        Ok(ends.map(|(a, p, _)| self.usage(a, p)).collect())
    }
}
