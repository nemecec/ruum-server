//! Rate limits per client IP for the operations that need no sign-in and write or check a
//! secret: `registerOAuthClient` (`POST /v1/oauth/register`, one stored row per call),
//! `exchangeToken` (`POST /v1/oauth/token`), `resolveShareLink`
//! (`POST /v1/share-links/resolve`, link passwords) and `previewInvitation`
//! (`POST /v1/invitations/preview`, invitation tokens; C-9, decision 0003-6). The contract gives
//! these four a `429` answer (`RateLimited`). The counters are per process; the tokens have 256
//! bits, so the limits only cut noise (moving them to the shared counters is a later card).
//!
//! Each operation has a fixed window of one minute per client IP. The client IP is the peer
//! address of the connection (`ConnectInfo<SocketAddr>`, which `ruum-server` sets). When the peer
//! is a proxy on a loopback or private address (Caddy), the last address of `X-Forwarded-For`
//! (the one that proxy added) is used. A request without a known peer (tests that call the
//! router directly) is not limited.

use crate::error::render;
use axum::extract::{ConnectInfo, Request};
use axum::http::{HeaderMap, HeaderValue, Method, header};
use axum::middleware::Next;
use axum::response::Response;
use ruum_core::{ApiError, ErrorCode, NodeId, TenantId, UserId};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The length of a window.
pub const WINDOW: Duration = Duration::from_secs(60);

/// The limited operations and their requests per client IP and window.
pub const LIMITS: &[(&str, u32)] = &[
    ("/v1/oauth/register", 10),
    ("/v1/oauth/token", 60),
    ("/v1/share-links/resolve", 30),
    ("/v1/invitations/preview", 30),
    ("/v1/issue-receipts/resolve", 30),
    ("/v1/issue-receipts/decision", 30),
];

/// When the table holds this many windows, the ended ones are dropped.
const PRUNE_AT: usize = 10_000;

#[derive(Clone, Copy)]
struct Window {
    start: Instant,
    count: u32,
}

/// The counters of the limited operations.
#[derive(Default)]
pub struct RateLimiter {
    windows: Mutex<HashMap<(&'static str, IpAddr), Window>>,
}

impl RateLimiter {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Counts a request; returns the seconds to wait when the limit is reached.
    fn hit(&self, path: &'static str, limit: u32, ip: IpAddr, now: Instant) -> Option<u64> {
        let mut w = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        if w.len() >= PRUNE_AT {
            w.retain(|_, x| now.duration_since(x.start) < WINDOW);
        }
        let x = w.entry((path, ip)).or_insert(Window {
            start: now,
            count: 0,
        });
        if now.duration_since(x.start) >= WINDOW {
            *x = Window {
                start: now,
                count: 0,
            };
        }
        if x.count >= limit {
            let left = WINDOW.saturating_sub(now.duration_since(x.start));
            return Some(left.as_secs().max(1));
        }
        x.count += 1;
        None
    }
}

fn is_proxy(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private(),
        IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

/// The client IP of a request whose peer is `peer`.
pub fn client_ip(peer: IpAddr, headers: &HeaderMap) -> IpAddr {
    if !is_proxy(peer) {
        return peer;
    }
    headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|s| s.trim().parse::<IpAddr>().ok())
        .next_back()
        .unwrap_or(peer)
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

/// A visitor key for [`PublicQueryLimiter`] (ephemeral in-memory only; never stored in meters or
/// database rows).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum VisitorKey {
    Ip(IpAddr),
    User(UserId),
}

impl VisitorKey {
    /// The key of a client address (review of V-1b, required change 1): an IPv6 address counts
    /// by its /64 prefix, because one visitor usually holds a whole /64 and could take a new
    /// address for each request. An IPv4 address (also when mapped into IPv6) counts alone.
    fn of_ip(ip: IpAddr) -> Self {
        match ip.to_canonical() {
            IpAddr::V6(v6) => {
                let bits = u128::from(v6) & !((1u128 << 64) - 1);
                VisitorKey::Ip(IpAddr::V6(bits.into()))
            }
            v4 => VisitorKey::Ip(v4),
        }
    }
}

/// Per-visitor and per-database fixed-window rate limiter for `queryPublicDatabase` (card V-1b).
///
/// The handler calls [`PublicQueryLimiter::check_visitor`] first, for every request, and
/// [`PublicQueryLimiter::check_database`] only after the publication lookup found a published
/// database (review of V-1b, required change 1): a request for a random `(tenant, node)` pair
/// therefore makes no database window, and a live database window is never dropped to make
/// room (a full table refuses with `429` instead). Both maps are bounded at [`PRUNE_AT`].
#[derive(Default)]
pub struct PublicQueryLimiter {
    visitors: Mutex<HashMap<VisitorKey, Window>>,
    databases: Mutex<HashMap<(TenantId, NodeId), Window>>,
}

/// A refusal of [`PublicQueryLimiter`]: the seconds to wait and the message.
pub type Limited = (u64, &'static str);

const VISITOR_LIMITED: &str = "too many public database queries from this visitor";
const DATABASE_LIMITED: &str = "this public database is busy; too many queries";

impl PublicQueryLimiter {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn peek_limited<K: Eq + std::hash::Hash>(
        map: &HashMap<K, Window>,
        key: &K,
        limit: u32,
        now: Instant,
    ) -> Option<u64> {
        if let Some(w) = map.get(key)
            && now.duration_since(w.start) < WINDOW
            && w.count >= limit
        {
            let left = WINDOW.saturating_sub(now.duration_since(w.start));
            return Some(left.as_secs().max(1));
        }
        None
    }

    /// Counts one hit. When the table is full of live windows, `evict` says whether the oldest
    /// live window may go (visitors) or the hit is refused (databases: `false`, so no flood can
    /// reset the window of a busy database).
    fn record_hit<K: Eq + std::hash::Hash + Clone>(
        map: &mut HashMap<K, Window>,
        key: K,
        now: Instant,
        evict: bool,
    ) -> bool {
        if map.len() >= PRUNE_AT && !map.contains_key(&key) {
            map.retain(|_, x| now.duration_since(x.start) < WINDOW);
            if map.len() >= PRUNE_AT {
                if !evict {
                    return false;
                }
                if let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, w)| w.start)
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&oldest);
                }
            }
        }
        let w = map.entry(key).or_insert(Window {
            start: now,
            count: 0,
        });
        if now.duration_since(w.start) >= WINDOW {
            *w = Window {
                start: now,
                count: 0,
            };
        }
        w.count += 1;
        true
    }

    /// Checks and counts one request of a visitor (client address and, when signed in, the
    /// user). Runs before any lookup, for every request, so probing unknown databases costs the
    /// visitor's own budget.
    pub fn check_visitor(
        &self,
        visitor_ip: Option<IpAddr>,
        visitor_user: Option<UserId>,
        per_visitor: u32,
        now: Instant,
    ) -> Result<(), Limited> {
        if per_visitor == 0 {
            return Err((1, VISITOR_LIMITED));
        }
        let keys: Vec<VisitorKey> = visitor_ip
            .map(VisitorKey::of_ip)
            .into_iter()
            .chain(visitor_user.map(VisitorKey::User))
            .collect();
        let mut visitors = self.visitors.lock().unwrap_or_else(|e| e.into_inner());
        for k in &keys {
            if let Some(wait) = Self::peek_limited(&visitors, k, per_visitor, now) {
                return Err((wait, VISITOR_LIMITED));
            }
        }
        for k in keys {
            Self::record_hit(&mut visitors, k, now, true);
        }
        Ok(())
    }

    /// Checks and counts one request against a published database. Call it only after the
    /// publication lookup found the database, so only real public databases hold windows.
    pub fn check_database(
        &self,
        tenant: TenantId,
        database: NodeId,
        per_database: u32,
        now: Instant,
    ) -> Result<(), Limited> {
        if per_database == 0 {
            return Err((1, DATABASE_LIMITED));
        }
        let mut dbs = self.databases.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(wait) = Self::peek_limited(&dbs, &(tenant, database), per_database, now) {
            return Err((wait, DATABASE_LIMITED));
        }
        if !Self::record_hit(&mut dbs, (tenant, database), now, false) {
            return Err((1, DATABASE_LIMITED));
        }
        Ok(())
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

    /// The order of the handler: the visitor first, the database after the lookup.
    #[allow(clippy::too_many_arguments)]
    fn check(
        l: &PublicQueryLimiter,
        ip: Option<IpAddr>,
        user: Option<UserId>,
        t: TenantId,
        db: NodeId,
        per_visitor: u32,
        per_database: u32,
        now: Instant,
    ) -> Result<(), Limited> {
        l.check_visitor(ip, user, per_visitor, now)?;
        l.check_database(t, db, per_database, now)
    }

    #[test]
    fn public_query_limiter_enforces_visitor_and_database_limits_independently() {
        let limiter = PublicQueryLimiter::default();
        let l = &limiter;
        let t = TenantId::new();
        let db1 = NodeId::new();
        let db2 = NodeId::new();
        let ip1: IpAddr = "203.0.113.10".parse().unwrap();
        let ip2: IpAddr = "203.0.113.11".parse().unwrap();
        let ip3: IpAddr = "203.0.113.12".parse().unwrap();
        let now = Instant::now();

        // Per-visitor cap = 2, per-database cap = 3.
        assert!(check(l, Some(ip1), None, t, db1, 2, 3, now).is_ok());
        assert!(check(l, Some(ip1), None, t, db1, 2, 3, now).is_ok());
        // Third request from ip1 is refused by visitor limit and does NOT consume db1's 3rd slot.
        let err = check(l, Some(ip1), None, t, db1, 2, 3, now).unwrap_err();
        assert!(err.1.contains("visitor"), "got {err:?}");
        // ip2 still gets db1's 3rd slot.
        assert!(check(l, Some(ip2), None, t, db1, 2, 3, now).is_ok());
        // ip3 now hits db1's per-database limit.
        let err = check(l, Some(ip3), None, t, db1, 2, 3, now).unwrap_err();
        assert!(err.1.contains("database"), "got {err:?}");
        // Another database (db2) is unaffected for ip3.
        assert!(check(l, Some(ip3), None, t, db2, 2, 3, now).is_ok());
        // Signed-in user limit holds even when IP changes.
        // (Fresh IPs: ip2 and ip3 already used their one request under a cap of 1.)
        let u = UserId::new();
        let ip4: IpAddr = "203.0.113.13".parse().unwrap();
        let ip5: IpAddr = "203.0.113.14".parse().unwrap();
        assert!(check(l, Some(ip4), Some(u), t, db2, 1, 5, now).is_ok());
        let err = check(l, Some(ip5), Some(u), t, db2, 1, 5, now).unwrap_err();
        assert!(err.1.contains("visitor"), "got {err:?}");
        // After WINDOW passes, limits reset.
        assert!(check(l, Some(ip1), None, t, db1, 2, 3, now + WINDOW).is_ok());
    }

    /// Review of V-1b, required change 1: the addresses of one IPv6 /64 share one window; an
    /// IPv4 address mapped into IPv6 counts as the IPv4 address.
    #[test]
    fn public_query_visitors_count_by_ipv6_prefix() {
        let l = PublicQueryLimiter::default();
        let now = Instant::now();
        let a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:ffff:ffff:ffff:fffe".parse().unwrap();
        let other: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert!(l.check_visitor(Some(a), None, 2, now).is_ok());
        assert!(l.check_visitor(Some(b), None, 2, now).is_ok());
        assert!(l.check_visitor(Some(b), None, 2, now).is_err());
        assert!(l.check_visitor(Some(other), None, 2, now).is_ok());

        let v4: IpAddr = "203.0.113.20".parse().unwrap();
        let mapped: IpAddr = "::ffff:203.0.113.20".parse().unwrap();
        let v4_next: IpAddr = "203.0.113.21".parse().unwrap();
        assert!(l.check_visitor(Some(v4), None, 1, now).is_ok());
        assert!(l.check_visitor(Some(mapped), None, 1, now).is_err());
        assert!(l.check_visitor(Some(v4_next), None, 1, now).is_ok());
    }

    /// Review of V-1b, required change 1: a flood of other database keys never resets the
    /// window of a live database; a full table refuses new databases instead.
    #[test]
    fn a_flood_of_database_keys_does_not_reset_a_live_window() {
        let l = PublicQueryLimiter::default();
        let t = TenantId::new();
        let target = NodeId::new();
        let now = Instant::now();
        for _ in 0..3 {
            assert!(l.check_database(t, target, 3, now).is_ok());
        }
        assert!(l.check_database(t, target, 3, now).is_err());
        let mut refused = 0;
        for i in 0..(PRUNE_AT + 50) {
            let at = now + Duration::from_millis(1 + (i as u64 % 100));
            if l.check_database(TenantId::new(), NodeId::new(), 3, at)
                .is_err()
            {
                refused += 1;
            }
        }
        assert!(refused > 0, "a full table refuses new databases");
        let err = l
            .check_database(t, target, 3, now + Duration::from_millis(200))
            .unwrap_err();
        assert!(err.1.contains("database"), "got {err:?}");
        // The window of the target ends on time, and its key has a place again.
        assert!(l.check_database(t, target, 3, now + WINDOW).is_ok());
    }
}
