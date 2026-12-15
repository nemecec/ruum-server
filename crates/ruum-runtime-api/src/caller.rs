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
//! a laptop: only a debug build takes it (a release build, the one of every image, refuses it
//! like any other value; Kimi review of RT-GATE, finding 5), and
//! `deploy/staging/tests/runtime-network.sh` refuses it anywhere in the staging deploy. Every
//! other value, or none, stops the binary with an error ([`network_setting`]).

use crate::core_api::CoreApi;
use crate::token::Workload;
use async_trait::async_trait;
use ruum_core::apps::runtime_api::wire::{PeerAnswer, PeerQuery, PeerTenantQuery};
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
/// other value is an error: the binary refuses to start rather than run without the check. The
/// test-only value works only in a debug build.
pub fn network_setting(value: Option<&str>) -> Result<NetworkSetting, String> {
    network_setting_of(value, cfg!(debug_assertions))
}

/// [`network_setting`] for a debug build (`debug`) or a release build.
pub fn network_setting_of(value: Option<&str>, debug: bool) -> Result<NetworkSetting, String> {
    match value.map(str::trim) {
        Some("core") => Ok(NetworkSetting::Core),
        Some(v) if v == TEST_ONLY_NO_NETWORK && debug => Ok(NetworkSetting::TestOnlyNone),
        Some(v) if v == TEST_ONLY_NO_NETWORK => Err(format!(
            "RUUM_RUNTIME_CALLER_NETWORK={TEST_ONLY_NO_NETWORK} is for tests of a debug build \
             only; a release build of the runtime API always checks the caller network"
        )),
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
    /// The network of `peer` before any token is read. `None`: unknown, or a lookup that needs
    /// the token (the core's, which overrides [`CallerNetwork::check`] and
    /// [`CallerNetwork::tenant_of`]).
    async fn identify(&self, peer: IpAddr) -> Option<NetworkIdentity>;

    /// The tenant of `peer` before any token is read: the per-tenant connection share of
    /// [`crate::serve`]. `None`: unknown (the share of unknown peers).
    async fn tenant_of(&self, peer: IpAddr) -> Option<TenantId> {
        self.identify(peer).await.map(|n| n.tenant)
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
    /// The core's answers of [`CallerNetwork::tenant_of`], each for [`TENANT_TTL`] (only the
    /// connection share uses them; the check of a request always asks the core).
    tenants: std::sync::Mutex<HashMap<IpAddr, (Option<TenantId>, std::time::Instant)>>,
}

/// How long [`CoreCallerNetwork`] keeps the tenant of a peer address for the connection share.
/// An address that moves to another tenant counts in the old tenant's share at most this long;
/// the access check of every request never uses it.
pub const TENANT_TTL: std::time::Duration = std::time::Duration::from_secs(5);

/// At most this many peer addresses in the tenant cache (full: it starts again empty).
const TENANTS_MAX: usize = 65_536;

impl CoreCallerNetwork {
    pub fn new(core: Arc<dyn CoreApi>) -> Self {
        Self {
            core,
            tenants: std::sync::Mutex::new(HashMap::new()),
        }
    }
}

#[async_trait]
impl CallerNetwork for CoreCallerNetwork {
    async fn identify(&self, _peer: IpAddr) -> Option<NetworkIdentity> {
        None
    }

    /// The core's `peer/tenant` (Kimi review of RT-GATE, finding 4), kept for [`TENANT_TTL`].
    /// A core that cannot answer: unknown (the share of unknown peers), kept as long.
    async fn tenant_of(&self, peer: IpAddr) -> Option<TenantId> {
        let peer = ruum_core::runtime::peers::canonical(peer);
        let now = std::time::Instant::now();
        if let Some((t, at)) = self
            .tenants
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&peer)
            && now.duration_since(*at) < TENANT_TTL
        {
            return *t;
        }
        let tenant = match self.core.peer_tenant(&PeerTenantQuery { peer }).await {
            Ok(a) => a.tenant,
            Err(e) => {
                tracing::warn!(target: "ruum::runtime_api", error = %e, "the tenant of a peer is not known");
                None
            }
        };
        let mut m = self.tenants.lock().unwrap_or_else(|e| e.into_inner());
        if m.len() >= TENANTS_MAX {
            m.clear();
        }
        m.insert(peer, (tenant, now));
        tenant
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
            network_setting_of(Some(TEST_ONLY_NO_NETWORK), true),
            Ok(NetworkSetting::TestOnlyNone)
        );
        // A release build (every image) never runs without the check.
        assert!(network_setting_of(Some(TEST_ONLY_NO_NETWORK), false).is_err());
        assert_eq!(
            network_setting_of(Some("core"), false),
            Ok(NetworkSetting::Core)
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
