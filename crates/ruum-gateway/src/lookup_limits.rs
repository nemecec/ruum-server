//! Rate limits before uncached host, cookie, bearer or partner-key lookups reach the database or
//! the core (backlogs G1A-3 and T-189).
//!
//! Each uncached lookup is charged to the requesting client's source bucket (IPv4 address or IPv6
//! `/64`, keyed BLAKE3 hash so no raw IP is kept). A cache hit costs nothing. So one source that
//! floods random host names, random cookies, random bearer tokens or random well-formed partner
//! keys is refused before the database or the core is asked, while another source (another space's
//! visitor, or a legitimate visitor on the same app) keeps its own bucket and is unaffected.
//!
//! For partner API keys (T-189), a per-app unknown-key budget also caps distributed unknown-key
//! floods against one app, answering the same `401` before the database or the core is asked.
//!
//! All default numbers below are provisional (chosen without production traffic; measure and tune
//! after real use, in the backlog's words).

use crate::connections::Warning;
use crate::reports::address;
use axum::http::HeaderMap;
use ruum_core::{NodeId, TenantId};
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::hash::Hash;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Length of one lookup-miss rate-limit window (provisional).
pub const LOOKUP_LIMIT_WINDOW: Duration = Duration::from_secs(60);

/// Provisional (backlog G1A-3): uncached host and custom-domain lookups per source address per
/// minute before the database or core is asked.
pub const HOST_MISS_PER_SOURCE_PER_MINUTE: u32 = 120;

/// Provisional (backlog G1A-3): uncached app session cookie, agent bearer, and failed app-binding
/// bearer lookups per source address per minute before the core is asked.
pub const CREDENTIAL_MISS_PER_SOURCE_PER_MINUTE: u32 = 120;

/// Provisional (backlog T-189): uncached partner API key lookups per source address per minute
/// before the database or core is asked (answered with `401`).
pub const PARTNER_KEY_MISS_PER_SOURCE_PER_MINUTE: u32 = 60;

/// Provisional (backlog T-189): unknown or invalid partner API key lookups per app per minute
/// before the database or core is asked (answered with `401`).
pub const PARTNER_KEY_UNKNOWN_PER_APP_PER_MINUTE: u32 = 300;

/// Provisional (backlog G1A-3): most source or app buckets kept in each lookup-limit map.
pub const LOOKUP_LIMIT_MAX_BUCKETS: usize = 50_000;

/// Opaque keyed hash of a client source address (IPv4 `/32` or IPv6 `/64`). Never holds a raw IP.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SourceKey([u8; 32]);

impl SourceKey {
    /// Fallback bucket when no peer address is present (e.g. direct unit calls without a listener).
    pub const UNKNOWN: Self = Self([0u8; 32]);
}

tokio::task_local! {
    static REQUEST_SOURCE: Option<SourceKey>;
}

/// Runs `f` with `source` as the current request's source bucket.
pub(crate) async fn with_source<F: Future>(source: SourceKey, f: F) -> F::Output {
    REQUEST_SOURCE.scope(Some(source), f).await
}

/// The current request's source bucket (`None` outside an HTTP request, such as WebSocket
/// background rechecks).
pub(crate) fn current_source() -> Option<SourceKey> {
    REQUEST_SOURCE.try_with(|s| *s).ok().flatten()
}

/// Settings for [`LookupLimits`]. Defaults are the named provisional constants above.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LookupLimitsConfig {
    pub window: Duration,
    pub host_miss_per_source: u32,
    pub credential_miss_per_source: u32,
    pub partner_key_miss_per_source: u32,
    pub partner_key_unknown_per_app: u32,
    pub max_buckets: usize,
}

impl Default for LookupLimitsConfig {
    fn default() -> Self {
        Self {
            window: LOOKUP_LIMIT_WINDOW,
            host_miss_per_source: HOST_MISS_PER_SOURCE_PER_MINUTE,
            credential_miss_per_source: CREDENTIAL_MISS_PER_SOURCE_PER_MINUTE,
            partner_key_miss_per_source: PARTNER_KEY_MISS_PER_SOURCE_PER_MINUTE,
            partner_key_unknown_per_app: PARTNER_KEY_UNKNOWN_PER_APP_PER_MINUTE,
            max_buckets: LOOKUP_LIMIT_MAX_BUCKETS,
        }
    }
}

struct WindowEntry {
    seq: u64,
    start: Instant,
    count: u32,
}

struct WindowState<K> {
    max_buckets: usize,
    window: Duration,
    next_seq: u64,
    entries: HashMap<K, WindowEntry>,
    /// `(seq, key)` ordered by window start so expired entries sit at the front.
    order: VecDeque<(u64, K)>,
}

impl<K: Hash + Eq + Clone> WindowState<K> {
    fn new(max_buckets: usize, window: Duration) -> Self {
        Self {
            max_buckets: max_buckets.max(1),
            window: window.max(Duration::from_millis(1)),
            next_seq: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn compact_if_needed(&mut self) {
        let limit = self.max_buckets.saturating_mul(2).saturating_add(64);
        if self.order.len() > limit {
            let entries = &self.entries;
            self.order
                .retain(|(seq, k)| entries.get(k).is_some_and(|e| e.seq == *seq));
        }
    }

    fn push_key(&mut self, key: &K) -> u64 {
        self.next_seq = self.next_seq.wrapping_add(1);
        let seq = self.next_seq;
        self.order.push_back((seq, key.clone()));
        seq
    }

    fn drop_expired_front(&mut self, now: Instant) {
        while let Some((seq, front_key)) = self.order.front() {
            match self.entries.get(front_key) {
                Some(e) if e.seq == *seq && now.duration_since(e.start) < self.window => break,
                Some(e) if e.seq == *seq => {
                    let (_, k) = self.order.pop_front().expect("checked front");
                    self.entries.remove(&k);
                }
                _ => {
                    self.order.pop_front();
                }
            }
        }
    }

    /// Makes room for a new `key` when the map is full: drops expired windows first, then drops
    /// the oldest live window that is NOT over `limit` (scanning at most 64 entries so a flood
    /// never causes O(N) work). Returns `Err(retry_after_secs)` if every inspected window is live
    /// and over its limit (fail closed without resetting over-limit attackers).
    fn ensure_room(&mut self, key: &K, limit: u32, now: Instant) -> Result<(), u64> {
        if self.entries.contains_key(key) {
            return Ok(());
        }
        self.drop_expired_front(now);
        if self.entries.len() < self.max_buckets {
            return Ok(());
        }
        let mut kept_over = Vec::new();
        let mut freed = false;
        for _ in 0..64 {
            let Some((seq, k)) = self.order.pop_front() else {
                break;
            };
            match self.entries.get(&k) {
                Some(e) if e.seq == seq => {
                    if now.duration_since(e.start) >= self.window || e.count < limit {
                        self.entries.remove(&k);
                        freed = true;
                        break;
                    }
                    kept_over.push((seq, k));
                }
                _ => {}
            }
        }
        for item in kept_over.into_iter().rev() {
            self.order.push_front(item);
        }
        if freed || self.entries.len() < self.max_buckets {
            Ok(())
        } else {
            let oldest = self
                .order
                .front()
                .and_then(|(_, k)| self.entries.get(k))
                .map(|e| e.start)
                .unwrap_or(now);
            let left = self.window.saturating_sub(now.duration_since(oldest));
            Err(left.as_secs().max(1))
        }
    }

    fn hit(&mut self, key: K, limit: u32, now: Instant) -> Option<u64> {
        if limit == 0 {
            return Some(self.window.as_secs().max(1));
        }
        if let Err(retry) = self.ensure_room(&key, limit, now) {
            return Some(retry);
        }
        let roll_needed = self
            .entries
            .get(&key)
            .is_some_and(|e| now.duration_since(e.start) >= self.window);
        if roll_needed || !self.entries.contains_key(&key) {
            let seq = self.push_key(&key);
            self.entries.insert(
                key,
                WindowEntry {
                    seq,
                    start: now,
                    count: 1,
                },
            );
            self.compact_if_needed();
            return None;
        }
        let e = self.entries.get_mut(&key).expect("present");
        if e.count >= limit {
            let left = self.window.saturating_sub(now.duration_since(e.start));
            return Some(left.as_secs().max(1));
        }
        e.count += 1;
        None
    }

    fn is_limited(&mut self, key: &K, limit: u32, now: Instant) -> Option<u64> {
        if limit == 0 {
            return Some(self.window.as_secs().max(1));
        }
        let e = self.entries.get(key)?;
        if now.duration_since(e.start) >= self.window {
            self.entries.remove(key);
            return None;
        }
        if e.count >= limit {
            let left = self.window.saturating_sub(now.duration_since(e.start));
            Some(left.as_secs().max(1))
        } else {
            None
        }
    }

    fn record(&mut self, key: K, limit: u32, now: Instant) {
        if self.ensure_room(&key, limit, now).is_err() {
            return;
        }
        let roll_needed = self
            .entries
            .get(&key)
            .is_some_and(|e| now.duration_since(e.start) >= self.window);
        if roll_needed || !self.entries.contains_key(&key) {
            let seq = self.push_key(&key);
            self.entries.insert(
                key,
                WindowEntry {
                    seq,
                    start: now,
                    count: 1,
                },
            );
            self.compact_if_needed();
        } else if let Some(e) = self.entries.get_mut(&key) {
            e.count = e.count.saturating_add(1);
        }
    }
}

struct WindowLimiter<K> {
    state: Mutex<WindowState<K>>,
}

impl<K: Hash + Eq + Clone> WindowLimiter<K> {
    fn new(max_buckets: usize, window: Duration) -> Self {
        Self {
            state: Mutex::new(WindowState::new(max_buckets, window)),
        }
    }

    fn hit(&self, key: K, limit: u32, now: Instant) -> Option<u64> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .hit(key, limit, now)
    }

    fn is_limited(&self, key: &K, limit: u32, now: Instant) -> Option<u64> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_limited(key, limit, now)
    }

    fn record(&self, key: K, limit: u32, now: Instant) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record(key, limit, now);
    }
}

/// Per-source and per-app miss rate limiters protecting the gateway's database and core API calls
/// (backlogs G1A-3 and T-189).
pub struct LookupLimits {
    config: LookupLimitsConfig,
    /// Random per-process key for hashing client addresses (no raw IPs kept).
    hash_key: [u8; 32],
    host_misses: WindowLimiter<SourceKey>,
    credential_misses: WindowLimiter<SourceKey>,
    app_binding_failures: WindowLimiter<SourceKey>,
    partner_key_sources: WindowLimiter<SourceKey>,
    partner_key_apps: WindowLimiter<(TenantId, NodeId)>,
}

impl Default for LookupLimits {
    fn default() -> Self {
        Self::new(LookupLimitsConfig::default())
    }
}

impl LookupLimits {
    pub fn new(config: LookupLimitsConfig) -> Self {
        let mut hash_key = [0u8; 32];
        rand::fill(&mut hash_key[..]);
        Self {
            host_misses: WindowLimiter::new(config.max_buckets, config.window),
            credential_misses: WindowLimiter::new(config.max_buckets, config.window),
            app_binding_failures: WindowLimiter::new(config.max_buckets, config.window),
            partner_key_sources: WindowLimiter::new(config.max_buckets, config.window),
            partner_key_apps: WindowLimiter::new(config.max_buckets, config.window),
            config,
            hash_key,
        }
    }

    /// Computes the keyed source bucket of a request's client address (IPv4 `/32` or IPv6 `/64`).
    pub fn source_key(&self, peer: Option<IpAddr>, headers: &HeaderMap) -> SourceKey {
        address::client(peer, headers)
            .and_then(|(ip, _)| {
                address::bucket_key(&self.hash_key, TenantId(Uuid::nil()), ip, address::Prefix::Host)
            })
            .map(SourceKey)
            .unwrap_or(SourceKey::UNKNOWN)
    }

    /// Counts one uncached host or custom-domain lookup for `source`. Returns `Some(retry_after)`
    /// when `source` is over its budget, before the database or core is asked (backlog G1A-3).
    pub fn admit_host_miss(&self, source: SourceKey) -> Option<u64> {
        let limited = self
            .host_misses
            .hit(source, self.config.host_miss_per_source, Instant::now());
        if limited.is_some() {
            static WARNING: Warning = Warning::new();
            if let Some(more) = WARNING.due() {
                tracing::warn!(
                    target: "ruum::gateway",
                    more,
                    "a source exceeded its uncached host-lookup budget"
                );
            }
        }
        limited
    }

    /// Counts one uncached session-cookie or agent-bearer lookup for `source`. Returns
    /// `Some(retry_after)` when `source` is over its budget, before the core is asked (G1A-3).
    pub fn admit_credential_miss(&self, source: SourceKey) -> Option<u64> {
        let limited = self.credential_misses.hit(
            source,
            self.config.credential_miss_per_source,
            Instant::now(),
        );
        if limited.is_some() {
            static WARNING: Warning = Warning::new();
            if let Some(more) = WARNING.due() {
                tracing::warn!(
                    target: "ruum::gateway",
                    more,
                    "a source exceeded its uncached credential-lookup budget"
                );
            }
        }
        limited
    }

    /// Whether `source` has exceeded its budget of failed `app_binding` token checks (read-only so
    /// valid uncached app-to-app calls are never limited).
    pub fn app_binding_source_limited(&self, source: SourceKey) -> Option<u64> {
        self.app_binding_failures.is_limited(
            &source,
            self.config.credential_miss_per_source,
            Instant::now(),
        )
    }

    /// Records one failed `app_binding` token check for `source`.
    pub fn record_app_binding_failure(&self, source: SourceKey) {
        self.app_binding_failures.record(
            source,
            self.config.credential_miss_per_source,
            Instant::now(),
        );
    }

    /// Checks both the per-source uncached partner-key budget and the per-app unknown-key budget
    /// before the database or core is asked (backlog T-189). Returns `false` when refused (caller
    /// answers `401`).
    pub fn admit_partner_key_miss(
        &self,
        source: SourceKey,
        tenant: TenantId,
        app: NodeId,
    ) -> bool {
        let now = Instant::now();
        if self
            .partner_key_apps
            .is_limited(&(tenant, app), self.config.partner_key_unknown_per_app, now)
            .is_some()
        {
            static APP_WARNING: Warning = Warning::new();
            if let Some(more) = APP_WARNING.due() {
                tracing::warn!(
                    target: "ruum::gateway",
                    tenant = %tenant,
                    app = %app,
                    more,
                    "an app exceeded its unknown partner-key lookup budget"
                );
            }
            return false;
        }
        if self
            .partner_key_sources
            .hit(source, self.config.partner_key_miss_per_source, now)
            .is_some()
        {
            static SRC_WARNING: Warning = Warning::new();
            if let Some(more) = SRC_WARNING.due() {
                tracing::warn!(
                    target: "ruum::gateway",
                    more,
                    "a source exceeded its uncached partner-key lookup budget"
                );
            }
            return false;
        }
        true
    }

    /// Records one unknown/invalid partner-key lookup against `(tenant, app)` (backlog T-189).
    pub fn record_partner_key_unknown(&self, tenant: TenantId, app: NodeId) {
        self.partner_key_apps.record(
            (tenant, app),
            self.config.partner_key_unknown_per_app,
            Instant::now(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn per_source_host_and_credential_limits_isolate_sources() {
        let limits = LookupLimits::new(LookupLimitsConfig {
            host_miss_per_source: 2,
            credential_miss_per_source: 2,
            ..LookupLimitsConfig::default()
        });
        let a = limits.source_key(Some(ip("198.51.100.1")), &HeaderMap::new());
        let b = limits.source_key(Some(ip("203.0.113.2")), &HeaderMap::new());
        assert_ne!(a, b);

        assert_eq!(limits.admit_host_miss(a), None);
        assert_eq!(limits.admit_host_miss(a), None);
        assert!(limits.admit_host_miss(a).is_some());
        // Source B has its own bucket.
        assert_eq!(limits.admit_host_miss(b), None);

        assert_eq!(limits.admit_credential_miss(a), None);
        assert_eq!(limits.admit_credential_miss(a), None);
        assert!(limits.admit_credential_miss(a).is_some());
        assert_eq!(limits.admit_credential_miss(b), None);
    }

    #[test]
    fn partner_key_budgets_limit_source_and_app_independently() {
        let limits = LookupLimits::new(LookupLimitsConfig {
            partner_key_miss_per_source: 2,
            partner_key_unknown_per_app: 3,
            ..LookupLimitsConfig::default()
        });
        let (t1, t2) = (TenantId::new(), TenantId::new());
        let (app1, app2) = (NodeId::new(), NodeId::new());
        let s1 = limits.source_key(Some(ip("198.51.100.1")), &HeaderMap::new());
        let s2 = limits.source_key(Some(ip("198.51.100.2")), &HeaderMap::new());
        let s3 = limits.source_key(Some(ip("198.51.100.3")), &HeaderMap::new());

        // Source 1 hits its per-source budget of 2.
        assert!(limits.admit_partner_key_miss(s1, t1, app1));
        limits.record_partner_key_unknown(t1, app1);
        assert!(limits.admit_partner_key_miss(s1, t1, app1));
        limits.record_partner_key_unknown(t1, app1);
        assert!(!limits.admit_partner_key_miss(s1, t1, app1));

        // Source 2 on the same app still passes until the app reaches 3 unknown keys.
        assert!(limits.admit_partner_key_miss(s2, t1, app1));
        limits.record_partner_key_unknown(t1, app1);
        assert!(!limits.admit_partner_key_miss(s3, t1, app1));

        // Another space's app is unaffected.
        assert!(limits.admit_partner_key_miss(s3, t2, app2));
    }

    #[test]
    fn forwarded_header_is_honored_only_behind_a_local_proxy() {
        let limits = LookupLimits::default();
        let mut xff = HeaderMap::new();
        xff.insert("x-forwarded-for", HeaderValue::from_static("198.51.100.9"));
        // Behind a local proxy (Caddy / localhost), X-Forwarded-For distinguishes sources.
        let proxied = limits.source_key(Some(ip("127.0.0.1")), &xff);
        let direct = limits.source_key(Some(ip("198.51.100.9")), &HeaderMap::new());
        assert_eq!(proxied, direct);
        // From a public peer, forged X-Forwarded-For is ignored.
        let forged = limits.source_key(Some(ip("203.0.113.5")), &xff);
        let public = limits.source_key(Some(ip("203.0.113.5")), &HeaderMap::new());
        assert_eq!(forged, public);
        assert_ne!(forged, direct);
    }

    #[test]
    fn full_window_limiter_keeps_over_limit_buckets_and_evicts_quiet_ones() {
        let limiter = WindowLimiter::new(3, Duration::from_secs(60));
        let t0 = Instant::now();
        // Attacker reaches limit (2).
        assert_eq!(limiter.hit(1u32, 2, t0), None);
        assert_eq!(limiter.hit(1u32, 2, t0), None);
        assert!(limiter.hit(1u32, 2, t0).is_some());
        // Quiet visitors fill remaining slots (count 1 < limit 2).
        assert_eq!(limiter.hit(2u32, 2, t0), None);
        assert_eq!(limiter.hit(3u32, 2, t0), None);
        // A new visitor evicts the oldest quiet bucket (2), NOT the over-limit attacker (1).
        assert_eq!(limiter.hit(4u32, 2, t0), None);
        assert!(limiter.hit(1u32, 2, t0).is_some());
        // Window reset frees everything.
        assert_eq!(limiter.hit(1u32, 2, t0 + Duration::from_secs(60)), None);
    }
}
