//! The caller's network identity (cards R-3 and RT-GATE; `contracts/apps/runtime.openapi.yaml`:
//! the runtime API finds the calling app "from the token and the network identity of the
//! sandbox, never from a header that the app sends").
//!
//! [`CallerNetwork`] is the border: given the TCP peer address of a request and the verified
//! token, whether the token's own sandbox sent it ([`CallerNetwork::check`]). Two
//! implementations:
//!
//! - [`CoreCallerNetwork`], the production one (card RT-GATE, backlog T-252): it asks the core's
//!   internal route `peer` with the app's token. The core answers from the runtime driver's own
//!   record of the address it gave each sandbox (`ruum_core::runtime::peers`: the Docker
//!   driver's container addresses on their app networks, the Kubernetes driver's pod
//!   addresses). The sandbox must have the token's tenant, app, deployment and environment.
//! - [`MemoryCallerNetwork`], addresses set by the caller (tests).
//!
//! An unknown peer, the address of a sandbox that stopped or was replaced, of another sandbox
//! or of more than one is refused `401` with the error of every other bad credential, and the
//! refusal is a security event in the log (IDs, the reason and the peer address, never the
//! token). A lookup that cannot answer is `503`. `X-Forwarded-For`, `Forwarded`, `X-Real-IP`,
//! `Ruum-*` and every other header are never read for identity: only the TCP peer counts.
//!
//! **Fail closed at start.** The `ruum-runtime-api` binary does not start without a caller
//! network: `RUUM_RUNTIME_CALLER_NETWORK` must be `core` ([`NetworkSetting::Core`]). The only
//! other value, [`TEST_ONLY_NO_NETWORK`], runs without network checks and exists for tests on
//! a laptop; `deploy/staging/tests/runtime-network.sh` refuses it anywhere in the staging
//! deploy, and every other value, or none, stops the binary with an error
//! ([`network_setting`]).

use crate::core_api::CoreApi;
use crate::token::Workload;
use async_trait::async_trait;
use ruum_core::apps::runtime_api::wire::{PeerAnswer, PeerQuery};
use ruum_core::identity::app_sign_in::AppEnv;
use ruum_core::{NodeId, TenantId};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, RwLock};
use uuid::Uuid;

/// The value of `RUUM_RUNTIME_CALLER_NETWORK` that runs **without** network checks. Only for
/// tests: never in a deploy (`deploy/staging/tests/runtime-network.sh`).
pub const TEST_ONLY_NO_NETWORK: &str = "none-test-only";

/// What `RUUM_RUNTIME_CALLER_NETWORK` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkSetting {
    /// [`CoreCallerNetwork`]: the driver's record, through the core.
    Core,
    /// No network checks ([`TEST_ONLY_NO_NETWORK`]).
    TestOnlyNone,
}

/// Reads the value of `RUUM_RUNTIME_CALLER_NETWORK` (`None`: not set). Not set, empty or any
/// other value is an error: the binary refuses to start rather than run without the check.
pub fn network_setting(value: Option<&str>) -> Result<NetworkSetting, String> {
    match value.map(str::trim) {
        Some("core") => Ok(NetworkSetting::Core),
        Some(v) if v == TEST_ONLY_NO_NETWORK => Ok(NetworkSetting::TestOnlyNone),
        None | Some("") => Err(
            "RUUM_RUNTIME_CALLER_NETWORK is not set: the runtime API does not start without a \
             caller network check (set it to `core`; card RT-GATE)"
                .into(),
        ),
        Some(_) => Err(
            "RUUM_RUNTIME_CALLER_NETWORK must be `core` (the runtime driver's record, through \
             the core); the runtime API does not start without a caller network check"
                .into(),
        ),
    }
}

/// The app network a peer address belongs to (what [`MemoryCallerNetwork`] holds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetworkIdentity {
    pub tenant: TenantId,
    pub app: NodeId,
    /// `None` when the network does not tell the environment (one network per app).
    pub environment: Option<AppEnv>,
    /// `None` when the network does not tell the deployment.
    pub deployment: Option<Uuid>,
}

impl NetworkIdentity {
    /// Whether a verified token of `tenant`, `app`, `deployment` and `environment` may come
    /// from here.
    pub fn admits(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        environment: AppEnv,
    ) -> bool {
        self.tenant == tenant
            && self.app == app
            && self.environment.is_none_or(|e| e == environment)
            && self.deployment.is_none_or(|d| d == deployment)
    }
}

/// The answer of [`CallerNetwork::check`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerCheck {
    /// The token's own sandbox sent the request.
    Admitted,
    /// Refused (`401`), with the reason for the log.
    Refused(&'static str),
    /// The lookup could not answer (`503`).
    Failed,
}

/// The network identity of a peer address (see the module docs).
#[async_trait]
pub trait CallerNetwork: Send + Sync {
    /// The network of `peer` before any token is read (the per-tenant connection share of
    /// [`crate::serve`]). `None`: unknown, or a lookup that needs the token (see
    /// [`CallerNetwork::identifies_before_token`]).
    async fn identify(&self, peer: IpAddr) -> Option<NetworkIdentity>;

    /// Whether [`CallerNetwork::identify`] can tell a peer's tenant before a token. A lookup
    /// that cannot (the core's) gives no per-tenant connection share.
    fn identifies_before_token(&self) -> bool {
        true
    }

    /// Whether the verified token `token` of `w` may come from `peer`.
    async fn check(&self, peer: IpAddr, token: &str, w: &Workload) -> PeerCheck {
        let _ = token;
        match self.identify(peer).await {
            Some(n) if n.admits(w.tenant, w.app, w.deployment, w.environment) => {
                PeerCheck::Admitted
            }
            Some(_) => PeerCheck::Refused("another_sandbox"),
            None => PeerCheck::Refused("unknown_peer"),
        }
    }
}

/// The production lookup (card RT-GATE): the core's internal route `peer`, which answers from
/// the runtime driver's record of its sandboxes' addresses. Every question carries the app's
/// token, so the core takes the caller only from it, and the answer never names another
/// sandbox. Not cached: an address that a stopped sandbox gave up is never answered from an
/// older lookup.
pub struct CoreCallerNetwork {
    core: Arc<dyn CoreApi>,
}

impl CoreCallerNetwork {
    pub fn new(core: Arc<dyn CoreApi>) -> Self {
        Self { core }
    }
}

#[async_trait]
impl CallerNetwork for CoreCallerNetwork {
    async fn identify(&self, _peer: IpAddr) -> Option<NetworkIdentity> {
        None
    }

    fn identifies_before_token(&self) -> bool {
        false
    }

    async fn check(&self, peer: IpAddr, token: &str, w: &Workload) -> PeerCheck {
        let q = PeerQuery {
            caller: ruum_core::apps::runtime_api::caller_of(w),
            peer: ruum_core::runtime::peers::canonical(peer),
        };
        match self.core.peer(token, &q).await {
            Ok(PeerAnswer::Admitted) => PeerCheck::Admitted,
            Ok(PeerAnswer::Refused) => PeerCheck::Refused("refused_by_the_driver_record"),
            Err(e) => {
                tracing::error!(target: "ruum::runtime_api", error = %e, "the caller network check failed");
                PeerCheck::Failed
            }
        }
    }
}

/// An in-memory lookup: addresses set by the caller (tests).
#[derive(Default)]
pub struct MemoryCallerNetwork {
    map: RwLock<HashMap<IpAddr, NetworkIdentity>>,
}

impl MemoryCallerNetwork {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, peer: IpAddr, id: NetworkIdentity) {
        self.map
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(peer, id);
    }

    pub fn remove(&self, peer: IpAddr) {
        self.map
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&peer);
    }
}

#[async_trait]
impl CallerNetwork for MemoryCallerNetwork {
    async fn identify(&self, peer: IpAddr) -> Option<NetworkIdentity> {
        self.map
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&peer)
            .copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_network_admits_only_its_app() {
        let t = TenantId(Uuid::now_v7());
        let a = NodeId(Uuid::now_v7());
        let b = NodeId(Uuid::now_v7());
        let d = Uuid::now_v7();
        let n = NetworkIdentity {
            tenant: t,
            app: a,
            environment: None,
            deployment: None,
        };
        assert!(n.admits(t, a, d, AppEnv::Live));
        assert!(n.admits(t, a, d, AppEnv::Preview));
        assert!(!n.admits(t, b, d, AppEnv::Live));
        assert!(!n.admits(TenantId(Uuid::now_v7()), a, d, AppEnv::Live));
        let live = NetworkIdentity {
            environment: Some(AppEnv::Live),
            ..n
        };
        assert!(!live.admits(t, a, d, AppEnv::Preview));
        let one = NetworkIdentity {
            deployment: Some(d),
            ..n
        };
        assert!(one.admits(t, a, d, AppEnv::Live));
        assert!(!one.admits(t, a, Uuid::now_v7(), AppEnv::Live));
    }

    /// The binary starts only with `core`, or with the test-only value; never without a
    /// setting, with an empty one or with another value.
    #[test]
    fn the_binary_needs_a_caller_network() {
        assert_eq!(network_setting(Some("core")), Ok(NetworkSetting::Core));
        assert_eq!(network_setting(Some(" core ")), Ok(NetworkSetting::Core));
        assert_eq!(
            network_setting(Some(TEST_ONLY_NO_NETWORK)),
            Ok(NetworkSetting::TestOnlyNone)
        );
        for bad in [
            None,
            Some(""),
            Some("  "),
            Some("none"),
            Some("off"),
            Some("0"),
            Some("memory"),
            Some("CORE"),
        ] {
            assert!(network_setting(bad).is_err(), "{bad:?} must not start");
        }
    }
}
