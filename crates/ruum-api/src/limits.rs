//! Rate limits per client IP for the operations that need no sign-in and write or check a
//! secret: `registerOAuthClient` (`POST /v1/oauth/register`, one stored row per call),
//! `exchangeToken` (`POST /v1/oauth/token`), `resolveShareLink`
//! (`POST /v1/share-links/resolve`, link passwords) and `previewInvitation`
//! (`POST /v1/invitations/preview`, invitation tokens; C-9, decision 0003-6). The contract gives
//! these four a `429` answer (`RateLimited`). The counters are per process; the tokens have 256
//! bits, so the limits only cut noise (moving them to the shared counters is a later card).
//!
//! Each operation has a fixed window of one minute per client IP. An IPv6 `/64` counts as one
//! client, and its `/48` has [`NETWORK_FACTOR`] times the allowance. The client IP is the peer
//! address of the connection (`ConnectInfo<SocketAddr>`, which `ruum-server` sets). When the peer
//! is a proxy on a loopback or private address (Caddy), the last address of `X-Forwarded-For`
//! (the one that proxy added) is used. A request without a known peer (tests that call the
//! router directly) is not limited.

use crate::error::render;
use axum::extract::{ConnectInfo, Request};
use axum::http::{HeaderMap, HeaderValue, Method, header};
use axum::middleware::Next;
use axum::response::Response;
use ruum_core::address::{AddressBucket, Prefix, bucket, is_proxy};
use ruum_core::windows::WindowCounts;
use ruum_core::{ApiError, ErrorCode};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The length of a window.
pub const WINDOW: Duration = Duration::from_secs(60);

/// The allowance of an IPv6 `/48` network bucket as a multiple of the `/64` host limit.
pub const NETWORK_FACTOR: u32 = 8;

/// The limited operations and their requests per client IPv4 (`/32`) or IPv6 (`/64`) and window.
/// IPv6 traffic is also counted against its `/48` bucket at `limit * NETWORK_FACTOR`.
pub const LIMITS: &[(&str, u32)] = &[
    ("/v1/oauth/register", 10),
    ("/v1/oauth/token", 60),
    ("/v1/share-links/resolve", 30),
    ("/v1/invitations/preview", 30),
    ("/v1/issue-receipts/resolve", 30),
    ("/v1/issue-receipts/decision", 30),
    ("/v1/me/identities/link", 10),
];

/// The most client addresses with a count, and the most IPv6 `/48` networks with one, over all
/// operations. A full table lets the oldest count go ([`WindowCounts`]): no address is refused
/// because of the requests of others. The networks have a table of their own, so many addresses of
/// a few networks do not push out the counts of these networks.
pub const MAX_WINDOWS: usize = 50_000;

type Counts = WindowCounts<(&'static str, AddressBucket)>;

/// The counters of the limited operations.
pub struct RateLimiter {
    /// By [`Prefix::Host`] and by [`Prefix::Network`].
    counts: Mutex<(Counts, Counts)>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::with_capacity(MAX_WINDOWS)
    }
}

impl RateLimiter {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn with_capacity(max: usize) -> Self {
        Self {
            counts: Mutex::new((Counts::new(WINDOW, max), Counts::new(WINDOW, max))),
        }
    }

    /// Counts a request; returns the seconds to wait when the limit is reached.
    fn hit(&self, path: &'static str, limit: u32, ip: IpAddr, now: Instant) -> Option<u64> {
        let host = bucket(ip, Prefix::Host).map(|b| (path, b));
        let network = bucket(ip, Prefix::Network).map(|b| (path, b));
        let mut counts = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        let (hosts, networks) = &mut *counts;
        let mut both = [
            (hosts, host, limit),
            (networks, network, limit.saturating_mul(NETWORK_FACTOR)),
        ];
        // Both limits first: a refused request counts nowhere.
        for (table, key, limit) in &mut both {
            if let Some(key) = key
                && let Some((n, left)) = table.get(key, now)
                && n >= *limit
            {
                return Some(left.as_secs().max(1));
            }
        }
        for (table, key, _) in &mut both {
            if let Some(key) = key {
                table.add(key, now);
            }
        }
        None
    }
}

/// The client IP of a request whose peer is `peer`, normalized with [`IpAddr::to_canonical`].
pub fn client_ip(peer: IpAddr, headers: &HeaderMap) -> IpAddr {
    if !is_proxy(peer) {
        return peer.to_canonical();
    }
    headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|s| s.trim().parse::<IpAddr>().ok())
        .next_back()
        .unwrap_or(peer)
        .to_canonical()
}

/// The middleware. Add it with `axum::middleware::from_fn_with_state(limiter, rate_limit)`.
pub async fn rate_limit(
    axum::extract::State(limiter): axum::extract::State<Arc<RateLimiter>>,
    req: Request,
    next: Next,
) -> Response {
    if req.method() != Method::POST {
        return next.run(req).await;
    }
    let Some(&(path, limit)) = LIMITS.iter().find(|(p, _)| *p == req.uri().path()) else {
        return next.run(req).await;
    };
    let Some(peer) = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
    else {
        return next.run(req).await;
    };
    let ip = client_ip(peer, req.headers());
    match limiter.hit(path, limit, ip, Instant::now()) {
        None => next.run(req).await,
        Some(wait) => {
            let mut res = render(
                ApiError::new(
                    ErrorCode::RateLimited,
                    "too many requests to this operation from your address",
                )
                .with_hint(format!("wait {wait} seconds and try again")),
            );
            if let Ok(v) = HeaderValue::from_str(&wait.to_string()) {
                res.headers_mut().insert(header::RETRY_AFTER, v);
            }
            res
        }
    }
}

/// Renders a `429 rate_limited` response with `Retry-After` (in seconds).
pub fn rate_limited_response(wait: u64, message: &str) -> Response {
    let mut res = render(
        ApiError::new(ErrorCode::RateLimited, message)
            .with_hint(format!("wait {wait} seconds and try again")),
    );
    if let Ok(v) = HeaderValue::from_str(&wait.to_string()) {
        res.headers_mut().insert(header::RETRY_AFTER, v);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::http::StatusCode;
    use axum::routing::post;
    use tower::ServiceExt;

    fn app() -> Router {
        Router::new()
            .route("/v1/oauth/register", post(|| async { "ok" }))
            .route("/v1/nodes", post(|| async { "ok" }))
            .layer(axum::middleware::from_fn_with_state(
                RateLimiter::new(),
                rate_limit,
            ))
    }

    async fn send(app: &Router, path: &str, peer: &str, xff: Option<&str>) -> StatusCode {
        let mut req = Request::builder().method(Method::POST).uri(path);
        if let Some(x) = xff {
            req = req.header("x-forwarded-for", x);
        }
        let mut req = req.body(Body::empty()).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo::<SocketAddr>(peer.parse().unwrap()));
        app.clone().oneshot(req).await.unwrap().status()
    }

    /// Unauthenticated registration is limited per client IP; other IPs and other operations
    /// are not affected.
    #[tokio::test]
    async fn registration_is_limited_per_client_ip() {
        let app = app();
        let limit = LIMITS[0].1;
        for _ in 0..limit {
            assert_eq!(
                send(&app, "/v1/oauth/register", "203.0.113.7:5000", None).await,
                StatusCode::OK
            );
        }
        assert_eq!(
            send(&app, "/v1/oauth/register", "203.0.113.7:5001", None).await,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            send(&app, "/v1/oauth/register", "203.0.113.8:5000", None).await,
            StatusCode::OK
        );
        for _ in 0..limit + 5 {
            assert_eq!(
                send(&app, "/v1/nodes", "203.0.113.7:5000", None).await,
                StatusCode::OK
            );
        }
        // Behind the proxy, the address the proxy added counts, not the proxy's.
        for _ in 0..limit {
            assert_eq!(
                send(
                    &app,
                    "/v1/oauth/register",
                    "127.0.0.1:443",
                    Some("198.51.100.1, 198.51.100.9")
                )
                .await,
                StatusCode::OK
            );
        }
        assert_eq!(
            send(
                &app,
                "/v1/oauth/register",
                "127.0.0.1:443",
                Some("198.51.100.9")
            )
            .await,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            send(
                &app,
                "/v1/oauth/register",
                "127.0.0.1:443",
                Some("198.51.100.10")
            )
            .await,
            StatusCode::OK
        );
    }

    /// C-9: `previewInvitation` is limited per client IP, 30 per minute, like `resolveShareLink`.
    #[tokio::test]
    async fn invitation_previews_are_limited_per_client_ip() {
        let app = Router::new()
            .route("/v1/invitations/preview", post(|| async { "ok" }))
            .layer(axum::middleware::from_fn_with_state(
                RateLimiter::new(),
                rate_limit,
            ));
        let limit = LIMITS
            .iter()
            .find(|(p, _)| *p == "/v1/invitations/preview")
            .unwrap()
            .1;
        assert_eq!(limit, 30);
        for _ in 0..limit {
            assert_eq!(
                send(&app, "/v1/invitations/preview", "203.0.113.20:1", None).await,
                StatusCode::OK
            );
        }
        assert_eq!(
            send(&app, "/v1/invitations/preview", "203.0.113.20:2", None).await,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            send(&app, "/v1/invitations/preview", "203.0.113.21:1", None).await,
            StatusCode::OK
        );
    }

    /// Card X-2: `resolveIssueReceipt` and `decideIssueReveal` are limited per client IP, 30 per
    /// minute, like `resolveShareLink` and `previewInvitation`.
    #[tokio::test]
    async fn issue_receipts_are_limited_per_client_ip() {
        let app = Router::new()
            .route("/v1/issue-receipts/resolve", post(|| async { "ok" }))
            .route("/v1/issue-receipts/decision", post(|| async { "ok" }))
            .layer(axum::middleware::from_fn_with_state(
                RateLimiter::new(),
                rate_limit,
            ));
        for path in ["/v1/issue-receipts/resolve", "/v1/issue-receipts/decision"] {
            let limit = LIMITS.iter().find(|(p, _)| *p == path).unwrap().1;
            assert_eq!(limit, 30);
            for _ in 0..limit {
                assert_eq!(
                    send(&app, path, "203.0.113.30:1", None).await,
                    StatusCode::OK
                );
            }
            assert_eq!(
                send(&app, path, "203.0.113.30:2", None).await,
                StatusCode::TOO_MANY_REQUESTS
            );
            assert_eq!(
                send(&app, path, "203.0.113.31:1", None).await,
                StatusCode::OK
            );
        }
    }

    /// Card A-34: `startIdentityLink` is limited per client IP, 10 per minute (in addition to its
    /// shared per-user limit).
    #[tokio::test]
    async fn identity_link_is_limited_per_client_ip() {
        let app = Router::new()
            .route("/v1/me/identities/link", post(|| async { "ok" }))
            .layer(axum::middleware::from_fn_with_state(
                RateLimiter::new(),
                rate_limit,
            ));
        let limit = LIMITS
            .iter()
            .find(|(p, _)| *p == "/v1/me/identities/link")
            .unwrap()
            .1;
        assert_eq!(limit, 10);
        for _ in 0..limit {
            assert_eq!(
                send(&app, "/v1/me/identities/link", "203.0.113.40:1", None).await,
                StatusCode::OK
            );
        }
        assert_eq!(
            send(&app, "/v1/me/identities/link", "203.0.113.40:2", None).await,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            send(&app, "/v1/me/identities/link", "203.0.113.41:1", None).await,
            StatusCode::OK
        );
    }

    #[test]
    fn a_window_ends() {
        let l = RateLimiter::default();
        let ip: IpAddr = "203.0.113.1".parse().unwrap();
        let t0 = Instant::now();
        assert!(l.hit("/x", 1, ip, t0).is_none());
        assert!(l.hit("/x", 1, ip, t0).is_some());
        assert!(l.hit("/x", 1, ip, t0 + WINDOW).is_none());
    }

    #[test]
    fn a_direct_peer_cannot_choose_its_address() {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", "10.0.0.1".parse().unwrap());
        let peer: IpAddr = "203.0.113.5".parse().unwrap();
        assert_eq!(client_ip(peer, &h), peer);
    }

    #[test]
    fn ipv6_slash64_and_slash48_buckets_are_enforced() {
        let l = RateLimiter::default();
        let t0 = Instant::now();
        let limit = 2u32;

        // Distinct /128 addresses within one /64 share a single host bucket.
        for host in 1..=limit {
            let ip: IpAddr = format!("2001:db8:1:2::{host}").parse().unwrap();
            assert!(l.hit("/v1/oauth/register", limit, ip, t0).is_none());
        }
        let extra: IpAddr = format!("2001:db8:1:2::{}", limit + 1).parse().unwrap();
        assert!(l.hit("/v1/oauth/register", limit, extra, t0).is_some());

        // Distinct /64 subnets within one /48 share the /48 network bucket (NETWORK_FACTOR * limit).
        let remaining_in_48 = limit * NETWORK_FACTOR - limit;
        for subnet in 0..remaining_in_48 {
            let ip: IpAddr = format!("2001:db8:1:{:x}::1", 0x10 + subnet)
                .parse()
                .unwrap();
            assert!(
                l.hit("/v1/oauth/register", limit, ip, t0).is_none(),
                "subnet {subnet}"
            );
        }
        let over_48: IpAddr = "2001:db8:1:ff::1".parse().unwrap();
        assert!(l.hit("/v1/oauth/register", limit, over_48, t0).is_some());

        // Another /48 still has its own allowance.
        let other_48: IpAddr = "2001:db8:2:1::1".parse().unwrap();
        assert!(l.hit("/v1/oauth/register", limit, other_48, t0).is_none());
    }

    #[test]
    fn ipv4_mapped_ipv6_shares_ipv4_bucket_and_proxy_rule() {
        let l = RateLimiter::default();
        let t0 = Instant::now();
        let v4: IpAddr = "203.0.113.7".parse().unwrap();
        let mapped: IpAddr = "::ffff:203.0.113.7".parse().unwrap();
        assert!(l.hit("/x", 1, v4, t0).is_none());
        assert!(l.hit("/x", 1, mapped, t0).is_some());

        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", "::ffff:203.0.113.9".parse().unwrap());
        let proxy: IpAddr = "::ffff:127.0.0.1".parse().unwrap();
        assert_eq!(
            client_ip(proxy, &h),
            "203.0.113.9".parse::<IpAddr>().unwrap()
        );
    }

    /// The tables stay bounded, and a full one never refuses an address that did nothing.
    #[test]
    fn a_full_table_does_not_refuse_a_quiet_address() {
        const MAX: usize = 20;
        let l = RateLimiter::with_capacity(MAX);
        let t0 = Instant::now();
        for i in 0..(MAX as u32 * 5) {
            let ip = IpAddr::from((0xcb00_7100u32 + i).to_be_bytes());
            assert!(l.hit("/x", 1, ip, t0).is_none(), "{ip}");
            // The address just counted keeps its limit.
            assert!(l.hit("/x", 1, ip, t0).is_some(), "{ip}");
            assert!(l.counts.lock().unwrap().0.len() <= MAX);
        }
        let quiet: IpAddr = "2001:db8:9::1".parse().unwrap();
        assert!(l.hit("/x", 1, quiet, t0).is_none());
        assert!(l.hit("/x", 1, quiet, t0).is_some());
        assert_eq!(l.counts.lock().unwrap().0.len(), MAX);
    }

    /// Many addresses of one network do not push out the count of the network.
    #[test]
    fn a_network_keeps_its_count_when_the_addresses_are_many() {
        const MAX: usize = 4;
        let l = RateLimiter::with_capacity(MAX);
        let t0 = Instant::now();
        let passed = (0..100u32)
            .map(|i| format!("2001:db8:7:{i:x}::1").parse::<IpAddr>().unwrap())
            .filter(|ip| l.hit("/x", 2, *ip, t0).is_none())
            .count();
        assert_eq!(passed, 2 * NETWORK_FACTOR as usize);
    }
}
