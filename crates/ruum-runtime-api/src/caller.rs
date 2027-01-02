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

use crate::core_api::{CoreApi, CoreError};
use crate::token::Workload;
use async_trait::async_trait;
use futures::FutureExt as _;
use ruum_core::apps::runtime_api::wire::{PeerAnswer, PeerQuery, PeerTenantQuery};
use ruum_core::identity::app_sign_in::AppEnv;
use ruum_core::{NodeId, TenantId};
use std::collections::HashMap;
use std::net::IpAddr;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::Duration;
use tokio::sync::{Semaphore, watch};
use tokio::time::Instant;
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
///
/// Only the connection share ([`CallerNetwork::tenant_of`]) uses kept answers, and its lookups
/// are shared fairly (card SMALL60, backlog T-444):
///
/// - An address has one lookup at a time; the connections that come meanwhile wait for it.
/// - At most [`LOOKUPS`] lookups run at a time, at most [`LOOKUPS_PER_TENANT`] of them for the
///   addresses of one tenant and [`LOOKUPS_NEW`] for addresses whose tenant is not known yet.
///   A lookup over a share waits for its turn, at most [`LOOKUP_WAIT`].
/// - A kept answer counts from the start of its lookup and is used for [`TENANT_TTL`], whatever
///   happens to the lookups after it. Then it only says in whose share the next lookup waits.
/// - A failed lookup gives no tenant (the share of unknown peers) and is kept only for
///   [`FAILED_TTL`].
/// - A connection that waits for a lookup is not in a tenant's connection share yet, so the
///   connections that wait are bounded too: [`WAITING_PER_TENANT`] for the addresses of one
///   tenant, [`WAITING_NEW`] for addresses whose tenant is not known yet. One over the bound does
///   not wait: it counts in the share of unknown peers.
pub struct CoreCallerNetwork {
    core: Arc<dyn CoreApi>,
    tenants: Arc<Tenants>,
}

/// How long [`CoreCallerNetwork`] keeps the tenant of a peer address for the connection share.
/// An address that moves to another tenant counts in the old tenant's share at most this long;
/// the access check of every request never uses it.
pub const TENANT_TTL: Duration = Duration::from_secs(5);

/// How long a failed lookup of an address is kept (provisional). Short, because the next lookup
/// can succeed; above zero, so an address whose lookups fail asks the core about twice a second
/// and not once for each connection.
pub const FAILED_TTL: Duration = Duration::from_millis(500);

/// Tenant lookups at a time in this process (provisional). The core answers 16 at a time in each
/// process and refuses more at once; the runtime API runs as two processes, so both together
/// stay within one core process.
pub const LOOKUPS: usize = 8;

/// Tenant lookups at a time for the addresses of one tenant (provisional): a quarter of
/// [`LOOKUPS`], so three busy tenants still leave places for the others.
pub const LOOKUPS_PER_TENANT: usize = 2;

/// Tenant lookups at a time for addresses whose tenant is not known yet (provisional): half of
/// [`LOOKUPS`]. More than one tenant's share, because the new addresses of all tenants use it.
pub const LOOKUPS_NEW: usize = 4;

/// How long a lookup waits for its turn (provisional). A lookup takes about 30 ms (T-271), so a
/// place is free long before; after this time the address counts as unknown.
pub const LOOKUP_WAIT: Duration = Duration::from_secs(2);

/// Connections at a time that wait for the lookups of one tenant's addresses (provisional): as many
/// as one address may open by default (`Caps::connections_per_peer`), so the connections of a
/// single address always wait for their answer. A sixteenth of all connections of the listener.
pub const WAITING_PER_TENANT: usize = 256;

/// Connections at a time that wait for the lookups of addresses whose tenant is not known yet
/// (provisional): a quarter of all connections of the listener. More than one tenant's bound,
/// because the new addresses of all tenants use it.
pub const WAITING_NEW: usize = 1024;

/// At most one warning in this time about lookups without an answer; it says how many there were.
const WARN_EVERY: Duration = Duration::from_secs(1);

/// At most this many peer addresses are kept (full: those without a fresh answer go first).
const TENANTS_MAX: usize = 65_536;

/// What is known about a peer address.
#[derive(Default)]
struct Known {
    /// The last answer, and until when it is used.
    answer: Option<(Option<TenantId>, Instant)>,
    /// The tenant of the last lookup that did not fail: whose share the next lookup counts in.
    /// Never an answer.
    share: Option<TenantId>,
    /// The lookup that runs.
    lookup: Option<Lookup>,
}

impl Known {
    fn fresh(&self, now: Instant) -> Option<Option<TenantId>> {
        self.answer
            .filter(|(_, until)| now < *until)
            .map(|(t, _)| t)
    }

    /// The lookup that runs. One whose task ended without an answer does not count.
    fn running(&self) -> Option<&Lookup> {
        self.lookup
            .as_ref()
            .filter(|l| l.answer.has_changed().is_ok())
    }
}

struct Lookup {
    started: Instant,
    /// `Some` once the lookup ended.
    answer: watch::Receiver<Option<Option<TenantId>>>,
}

/// What the addresses of one tenant use now. It is kept while a lookup or a connection uses it.
struct Share {
    places: Arc<Semaphore>,
    lookups: usize,
    waiting: usize,
}

/// The use of a [`Share`] by a lookup or by a connection that waits for one, until it is dropped.
struct InShare {
    tenants: Arc<Tenants>,
    share: Option<TenantId>,
    waits: bool,
}

impl Drop for InShare {
    fn drop(&mut self) {
        let mut shares = self.tenants.shares();
        if let Some(s) = shares.get_mut(&self.share) {
            let n = if self.waits {
                &mut s.waiting
            } else {
                &mut s.lookups
            };
            *n = n.saturating_sub(1);
            if s.waiting == 0 && s.lookups == 0 {
                shares.remove(&self.share);
            }
        }
    }
}

/// The kept answers and the places of the lookups. Who needs both locks takes `peers` first.
struct Tenants {
    peers: Mutex<HashMap<IpAddr, Known>>,
    /// All places.
    places: Arc<Semaphore>,
    /// The shares in use (`None`: addresses of no known tenant).
    shares: Mutex<HashMap<Option<TenantId>, Share>>,
    /// The last warning, and how many were left out since.
    warned: Mutex<(Option<Instant>, u64)>,
}

impl Tenants {
    fn new() -> Self {
        Self {
            peers: Mutex::new(HashMap::new()),
            places: Arc::new(Semaphore::new(LOOKUPS)),
            shares: Mutex::new(HashMap::new()),
            warned: Mutex::new((None, 0)),
        }
    }

    fn peers(&self) -> MutexGuard<'_, HashMap<IpAddr, Known>> {
        self.peers.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn shares(&self) -> MutexGuard<'_, HashMap<Option<TenantId>, Share>> {
        self.shares.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `f` on `share`, which is made when nobody uses it.
    fn with_share<T>(&self, share: Option<TenantId>, f: impl FnOnce(&mut Share) -> T) -> T {
        let places = if share.is_some() {
            LOOKUPS_PER_TENANT
        } else {
            LOOKUPS_NEW
        };
        f(self.shares().entry(share).or_insert_with(|| Share {
            places: Arc::new(Semaphore::new(places)),
            lookups: 0,
            waiting: 0,
        }))
    }

    /// A connection begins to wait for a lookup of `share`. `None`: as many as may wait do.
    fn wait(self: &Arc<Self>, share: Option<TenantId>) -> Option<InShare> {
        let max = if share.is_some() {
            WAITING_PER_TENANT
        } else {
            WAITING_NEW
        };
        // Over the bound the share has waiting connections, so it was not made here.
        let waits = self.with_share(share, |s| {
            let free = s.waiting < max;
            s.waiting += usize::from(free);
            free
        });
        waits.then(|| InShare {
            tenants: self.clone(),
            share,
            waits: true,
        })
    }

    /// Asks the core for the tenant of `peer` in a place of `share`'s own places first, then in
    /// one of all: a tenant with many lookups never has more than its share in the common queue.
    async fn ask(
        self: &Arc<Self>,
        core: &dyn CoreApi,
        peer: IpAddr,
        share: Option<TenantId>,
    ) -> Result<Option<TenantId>, CoreError> {
        let own = self.with_share(share, |s| {
            s.lookups += 1;
            s.places.clone()
        });
        let _in_share = InShare {
            tenants: self.clone(),
            share,
            waits: false,
        };
        let turn = async { (own.acquire().await, self.places.acquire().await) };
        match tokio::time::timeout(LOOKUP_WAIT, turn).await {
            Ok((Ok(_own), Ok(_place))) => core
                .peer_tenant(&PeerTenantQuery { peer })
                .await
                .map(|a| a.tenant),
            _ => Err(CoreError("no place for the lookup in time".into())),
        }
    }

    /// Whether to write a warning now ([`WARN_EVERY`]), and how many were left out before it.
    fn warn_now(&self, now: Instant) -> Option<u64> {
        let mut w = self.warned.lock().unwrap_or_else(|e| e.into_inner());
        if w.0
            .is_some_and(|last| now.duration_since(last) < WARN_EVERY)
        {
            w.1 += 1;
            return None;
        }
        let left_out = w.1;
        *w = (Some(now), 0);
        Some(left_out)
    }

    fn warn(&self, error: &CoreError) {
        if let Some(left_out) = self.warn_now(Instant::now()) {
            tracing::warn!(target: "ruum::runtime_api", error = %error, left_out, "the tenant of a peer is not known");
        }
    }

    /// Makes room for one more address.
    fn make_room(peers: &mut HashMap<IpAddr, Known>, max: usize, now: Instant) {
        if peers.len() < max {
            return;
        }
        peers.retain(|_, k| k.running().is_some() || k.fresh(now).is_some());
        // Nearly all fresh: start again, so that not every new address walks the whole map.
        if peers.len() > max / 2 {
            peers.retain(|_, k| k.running().is_some());
        }
    }
}

impl CoreCallerNetwork {
    pub fn new(core: Arc<dyn CoreApi>) -> Self {
        Self {
            core,
            tenants: Arc::new(Tenants::new()),
        }
    }

    /// Starts the lookup of `peer` in a task of its own, so that it ends also when the connection
    /// that asked first goes away.
    fn start(&self, peer: IpAddr, share: Option<TenantId>, started: Instant) -> Lookup {
        let (tx, answer) = watch::channel(None);
        let (core, tenants) = (self.core.clone(), self.tenants.clone());
        tokio::spawn(async move {
            // A panic is a failed lookup like any other: kept for a moment, its share given back.
            let got = AssertUnwindSafe(tenants.ask(core.as_ref(), peer, share))
                .catch_unwind()
                .await
                .unwrap_or_else(|_| Err(CoreError("the lookup stopped".into())));
            if let Err(e) = &got {
                tenants.warn(e);
            }
            let tenant = {
                let mut peers = tenants.peers();
                let known = peers.entry(peer).or_default();
                known.lookup = None;
                match got {
                    Ok(t) => {
                        known.answer = Some((t, started + TENANT_TTL));
                        known.share = t;
                        t
                    }
                    Err(_) => {
                        // The answer before is over: a lookup starts only then.
                        known.answer = Some((None, Instant::now() + FAILED_TTL));
                        None
                    }
                }
            };
            let _ = tx.send(Some(tenant));
        });
        Lookup { started, answer }
    }
}

#[async_trait]
impl CallerNetwork for CoreCallerNetwork {
    async fn identify(&self, _peer: IpAddr) -> Option<NetworkIdentity> {
        None
    }

    /// The core's `peer/tenant` (Kimi review of RT-GATE, finding 4), kept for [`TENANT_TTL`]; see
    /// [`CoreCallerNetwork`]. A core that cannot answer: unknown (the share of unknown peers).
    async fn tenant_of(&self, peer: IpAddr) -> Option<TenantId> {
        let peer = ruum_core::runtime::peers::canonical(peer);
        // `_waits` counts this connection until it has its answer or goes away.
        let (_waits, mut answer) = {
            let now = Instant::now();
            let mut peers = self.tenants.peers();
            if !peers.contains_key(&peer) {
                Tenants::make_room(&mut peers, TENANTS_MAX, now);
            }
            let known = peers.entry(peer).or_default();
            if let Some(tenant) = known.fresh(now) {
                return tenant;
            }
            // Its answer may be as old as the lookup: too old for a connection of now.
            if let Some(l) = known.running()
                && now.duration_since(l.started) >= TENANT_TTL
            {
                return None;
            }
            let Some(waits) = self.tenants.wait(known.share) else {
                self.tenants
                    .warn(&CoreError("too many connections wait for a lookup".into()));
                return None;
            };
            let answer = match known.running() {
                Some(l) => l.answer.clone(),
                None => {
                    let l = self.start(peer, known.share, now);
                    let answer = l.answer.clone();
                    known.lookup = Some(l);
                    answer
                }
            };
            (waits, answer)
        };
        let ended = answer.wait_for(Option::is_some).await;
        ended.ok().and_then(|t| *t).flatten()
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
mod lookup_tests;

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
