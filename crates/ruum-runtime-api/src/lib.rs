//! The runtime API (card R-3; `contracts/apps/runtime.openapi.yaml`, `docs/STEP3.md`
//! "Processes" and "How an app runs"): what a running app may call at `http://ruum.internal`.
//!
//! Like the gateway (decision 0006-1), the binary holds **no tenant keys, no signing key and no
//! database credential**. It holds the public key set of workload tokens (which also checks the
//! delegated tokens that the core signs), the public key set of the gateway's user tokens and
//! the address of the core's internal listener; every question about a tenant goes to the core
//! ([`core_api`]), with the app's own token, which the core checks again.
//!
//! Modules (`docs/STEP3.md` "Shared files"):
//!
//! - [`api`]: the six operations of the contract (this card).
//! - [`token`]: workload, user and delegated tokens.
//! - [`core_api`]: the core's internal API and the principal cache.
//! - [`caller`]: the caller's network identity.
//! - [`limits`]: fair share and limits.
//! - [`internal`]: the internal gateway for app-to-app calls (card G-3).
//! - [`scheduler`]: the job scheduler (card R-5).
//! - [`events`]: the event delivery to subscribers (card R-6).
//!
//! The runtime API container is the only hop between tenant networks in production (decision
//! 0006 G): it listens only on its service port of each app network and never forwards a request
//! to an address that an app named.

pub mod api;
pub mod caller;
pub mod core_api;
pub mod events;
pub mod internal;
pub mod keys;
pub mod limits;
pub mod scheduler;
pub mod token;

use axum::Router;
use axum::routing::{get, post};
use caller::CallerNetwork;
use core_api::{CoreApi, PrincipalCache};
use hyper_util::rt::{TokioIo, TokioTimer};
use limits::{Caps, Limiter};
use ruum_core::process::Stop;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use token::KeySet;

/// The settings of the runtime API.
#[derive(Clone, Debug)]
pub struct Config {
    /// The instance's origin: `iss` of every token it checks and makes.
    pub issuer: String,
    /// The host name of the API (`ruum.internal`), lower case.
    pub internal_host: String,
    pub caps: Caps,
    /// Internal gateway calls send their final status to the core after the call
    /// (`POST /call-done`, card G-3c), and the core writes the call's telemetry row then.
    /// On by default since card G-3d (backlog T-264): the release of G-3c, which has
    /// `/call-done`, runs on every core (expand, then contract; Kimi re-check of G-3c, finding
    /// 3). Off (`RUUM_RUNTIME_CALL_STATUS_AFTER=false`, see [`call_status_after_setting`]): the
    /// core writes the row before the call, without a status, as before G-3c. The core keeps
    /// that path for a runtime API of an earlier release.
    pub call_status_after: bool,
    /// `publishAppEvent` publishes (card R-6b3; `RUUM_RUNTIME_APP_EVENTS`, off by default, see
    /// [`app_events_setting`]). Off: a declared topic is `501`, as before the card. The core has a
    /// switch of its own (`RUUM_APP_EVENTS`): with only one of them on, nothing is published.
    pub app_events: bool,
}

impl Config {
    pub fn new(issuer: &str, internal_host: &str) -> Self {
        Self {
            issuer: issuer.trim_end_matches('/').to_string(),
            internal_host: internal_host.trim_end_matches('.').to_ascii_lowercase(),
            caps: Caps::default(),
            call_status_after: true,
            app_events: false,
        }
    }
}

/// The value of the setting `RUUM_RUNTIME_CALL_STATUS_AFTER` (card G-3d, backlog T-264):
/// unset is the default ([`Config::call_status_after`], on); `true` or `false` sets it. Any
/// other value is an error, and the binary does not start (fail closed: a typo never turns the
/// status rows off without notice).
pub fn call_status_after_setting(value: Option<&str>) -> Result<bool, String> {
    match value.map(str::trim) {
        None | Some("") => Ok(true),
        Some(v) if v.eq_ignore_ascii_case("true") => Ok(true),
        Some(v) if v.eq_ignore_ascii_case("false") => Ok(false),
        Some(_) => Err("the call status setting must be true or false".into()),
    }
}

/// The value of the setting `RUUM_RUNTIME_APP_EVENTS` (card R-6b3): `on` or `off`; unset is off. Any
/// other value is an error, and the binary does not start.
pub fn app_events_setting(value: Option<&str>) -> Result<bool, String> {
    match value.map(str::trim) {
        None | Some("" | "off") => Ok(false),
        Some("on") => Ok(true),
        Some(_) => Err("the setting of app events must be on or off".into()),
    }
}

/// The runtime API: its keys, the core client and its state.
pub struct RuntimeApi {
    pub config: Config,
    /// The key set of workload and delegated tokens; read again while it runs (card RT-SEC,
    /// [`keys`]).
    pub workload_keys: Arc<keys::SharedKeys>,
    /// The key set of the gateway's user tokens; read again while it runs.
    pub user_keys: Arc<keys::SharedKeys>,
    pub core: Arc<dyn CoreApi>,
    /// The caller's network identity; `None`: no network checks (tests only; the binary does
    /// not start without one, see [`caller`]).
    pub network: Option<Arc<dyn CallerNetwork>>,
    /// Fixed test upstreams by target app ID (used by acceptance tests; never from request input).
    pub upstreams: internal::TestUpstreams,
    /// HTTP client for forwarding internal gateway calls to called apps (no redirects, no proxy).
    pub upstream_http: reqwest::Client,
    pub principals: PrincipalCache,
    pub replay: api::ReplaySet,
    pub limiter: Arc<Limiter>,
    /// The app-to-app calls that run.
    pub(crate) calls: Arc<internal::Running>,
}

impl RuntimeApi {
    pub fn new(
        config: Config,
        workload_keys: KeySet,
        user_keys: KeySet,
        core: Arc<dyn CoreApi>,
    ) -> Self {
        let limiter = Limiter::new(config.caps);
        Self {
            config,
            workload_keys: Arc::new(keys::SharedKeys::new(workload_keys)),
            user_keys: Arc::new(keys::SharedKeys::new(user_keys)),
            core,
            network: None,
            upstreams: internal::TestUpstreams::default(),
            upstream_http: internal::upstream_client(),
            principals: PrincipalCache::default(),
            replay: api::ReplaySet::default(),
            limiter,
            calls: Arc::default(),
        }
    }

    /// Uses these key sets, which [`keys::spawn_reload`] replaces when their files change (card
    /// RT-SEC, backlog T-276).
    pub fn with_shared_keys(
        mut self,
        workload: Arc<keys::SharedKeys>,
        user: Arc<keys::SharedKeys>,
    ) -> Self {
        self.workload_keys = workload;
        self.user_keys = user;
        self
    }

    /// Checks every token against the network identity of its caller.
    pub fn with_network(mut self, network: Arc<dyn CallerNetwork>) -> Self {
        self.network = Some(network);
        self
    }
}

/// The router of the contract's operations and the internal gateway.
pub fn router(rt: Arc<RuntimeApi>) -> Router {
    Router::new()
        .route("/v1/self", get(api::get_app_self))
        .route("/v1/self/users", get(api::list_app_self_users))
        .route("/v1/token/exchange", post(api::exchange))
        .route(
            "/v1/bindings/{binding}/token",
            post(api::issue_binding_token),
        )
        .route("/v1/nodes/{node_id}/content", get(api::read_bound_content))
        .route(
            "/v1/nodes/{node_id}/children",
            get(api::list_bound_children),
        )
        .route("/v1/events/{topic}", post(api::publish_app_event))
        .fallback(api::fallback)
        .layer(axum::middleware::from_fn_with_state(
            rt.clone(),
            api::host_only,
        ))
        .with_state(rt)
}

/// Open connections by key (a peer address, a tenant).
struct Slots<K>(Mutex<HashMap<K, usize>>);

impl<K: std::hash::Hash + Eq + Copy> Slots<K> {
    fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(HashMap::new())))
    }

    /// One more connection of `key`, unless it has `cap` already.
    fn take(self: &Arc<Self>, key: K, cap: usize) -> Option<Slot<K>> {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let n = m.entry(key).or_default();
        if *n >= cap {
            if *n == 0 {
                m.remove(&key);
            }
            return None;
        }
        *n += 1;
        Some(Slot {
            slots: self.clone(),
            key,
        })
    }
}

/// An open connection of a key; dropping it frees the place.
struct Slot<K: std::hash::Hash + Eq + Copy> {
    slots: Arc<Slots<K>>,
    key: K,
}

impl<K: std::hash::Hash + Eq + Copy> Drop for Slot<K> {
    fn drop(&mut self) {
        let mut m = self.slots.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = m.get_mut(&self.key) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                m.remove(&self.key);
            }
        }
    }
}

/// Serves the API on `listener` (HTTP/1): a header read timeout, at most
/// [`Caps::connections`] open connections and [`Caps::connections_per_peer`] per peer address,
/// and with a caller network lookup [`Caps::connections_per_tenant`] per tenant (the peers the
/// lookup does not know share one such share); a connection over a cap is closed at once (who is
/// refused first: `crate::limits`). The TCP peer of each request goes to [`caller`].
pub async fn serve(listener: tokio::net::TcpListener, rt: Arc<RuntimeApi>) -> std::io::Result<()> {
    serve_until(listener, rt, Stop::never(), STOP_DRAIN)
        .await
        .map(|_| ())
}

/// How long the open requests and the runs of jobs get after the stop signal. The pod's grace time
/// is longer (the chart; `deploy/staging/tests/run.sh` checks it).
pub const STOP_DRAIN: std::time::Duration = std::time::Duration::from_secs(25);

/// What was still open when the time of [`serve_until`] ran out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cut {
    pub connections: usize,
    /// App-to-app calls, with or without the connection of their caller.
    pub calls: usize,
}

/// [`serve`] until `stop`: then it takes no new connection, an unused one closes, and an open
/// request may go on for `drain`, and so may an app-to-app call whose caller went away (its row
/// is written at its end).
pub async fn serve_until(
    listener: tokio::net::TcpListener,
    rt: Arc<RuntimeApi>,
    stop: Stop,
    drain: std::time::Duration,
) -> std::io::Result<Cut> {
    use tower::ServiceExt as _;
    let caps = rt.config.caps;
    let network = rt.network.clone();
    let calls = rt.calls.clone();
    let app = router(rt);
    let all = Arc::new(tokio::sync::Semaphore::new(caps.connections));
    let peers: Arc<Slots<IpAddr>> = Slots::new();
    let tenants: Arc<Slots<Option<ruum_core::TenantId>>> = Slots::new();
    let stopped = stop.clone().stopped();
    tokio::pin!(stopped);
    loop {
        let accepted = tokio::select! {
            biased;
            () = &mut stopped => break,
            a = listener.accept() => a,
        };
        let (stream, peer) = match accepted {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!(target: "ruum::runtime_api", error = %e, "accept failed");
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                continue;
            }
        };
        let Ok(permit) = all.clone().try_acquire_owned() else {
            tracing::warn!(target: "ruum::runtime_api", "a connection was closed at the connection cap");
            continue;
        };
        let Some(slot) = peers.take(peer.ip(), caps.connections_per_peer) else {
            tracing::warn!(target: "ruum::runtime_api", "a connection was closed at the peer's connection cap");
            continue;
        };
        let app = app.clone();
        let network = network.clone();
        let tenants = tenants.clone();
        let stop = stop.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _slot = slot;
            // With a lookup, the tenant's share of the connections (the lookup runs here, not
            // in the accept loop, so a slow lookup never stops other peers' accepts).
            // Peers the lookup does not know share one such share (their requests get `401`).
            // The core's lookup answers the tenant without a token (`peer/tenant`, Kimi review
            // of RT-GATE, finding 4).
            let _tenant_slot = match &network {
                None => None,
                Some(net) => {
                    let tenant = net.tenant_of(peer.ip()).await;
                    match tenants.take(tenant, caps.connections_per_tenant) {
                        Some(s) => Some(s),
                        None => {
                            tracing::warn!(
                                target: "ruum::runtime_api",
                                tenant = ?tenant,
                                "a connection was closed at the tenant's connection cap"
                            );
                            return;
                        }
                    }
                }
            };
            let service = hyper::service::service_fn(
                move |mut req: hyper::Request<hyper::body::Incoming>| {
                    req.extensions_mut()
                        .insert(axum::extract::ConnectInfo::<SocketAddr>(peer));
                    let app = app.clone();
                    async move { app.oneshot(req.map(axum::body::Body::new)).await }
                },
            );
            let mut b = hyper::server::conn::http1::Builder::new();
            b.timer(TokioTimer::new())
                .header_read_timeout(caps.header_timeout);
            let connection = b.serve_connection(TokioIo::new(stream), service);
            tokio::pin!(connection);
            tokio::select! {
                _ = connection.as_mut() => return,
                () = stop.stopped() => {}
            }
            // The answer that runs is the last one of this connection.
            connection.as_mut().graceful_shutdown();
            let _ = connection.await;
        });
    }
    drop(listener);
    // A call is counted while its connection is open, so none is missed between the two.
    let open = || Cut {
        connections: caps.connections - all.available_permits(),
        calls: calls.count(),
    };
    let _ = tokio::time::timeout(drain, async {
        while open() != Cut::default() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
    Ok(open())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_events_are_off_by_default_and_the_setting_is_strict() {
        assert!(!Config::new("https://ruum.example", "ruum.internal").app_events);
        for off in [None, Some(""), Some(" "), Some("off")] {
            assert_eq!(app_events_setting(off), Ok(false));
        }
        assert_eq!(app_events_setting(Some(" on ")), Ok(true));
        for bad in ["true", "1", "ON", "onn"] {
            assert!(app_events_setting(Some(bad)).is_err(), "{bad}");
        }
    }

    /// Card G-3d (backlog T-264): status rows are on by default; the setting turns them off,
    /// and a value that is not `true` or `false` stops the start.
    #[test]
    fn call_status_after_is_on_by_default_and_its_setting_is_strict() {
        assert!(Config::new("https://ruum.example", "ruum.internal").call_status_after);
        assert_eq!(call_status_after_setting(None), Ok(true));
        assert_eq!(call_status_after_setting(Some(" ")), Ok(true));
        assert_eq!(call_status_after_setting(Some("true")), Ok(true));
        assert_eq!(call_status_after_setting(Some("FALSE")), Ok(false));
        assert_eq!(call_status_after_setting(Some(" false ")), Ok(false));
        for bad in ["0", "off", "no", "yes", "1", "flase"] {
            assert!(call_status_after_setting(Some(bad)).is_err(), "{bad}");
        }
    }
}
