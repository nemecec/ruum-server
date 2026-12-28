//! Shared public database query rate limits (card PUBQ-2, backlog T-250; design 9.9, 21.2).
//!
//! [`PublicQueryLimiterStore`] enforces fixed-window (60 s) per-visitor and per-database caps for
//! `queryPublicDatabase`:
//!
//! - [`MemoryPublicQueryLimiter`]: single-process in-memory implementation for unit tests and
//!   no-database mode.
//! - [`PgPublicQueryLimiter`]: Postgres-backed shared implementation (`public_query_limits`,
//!   migration 0041) so multiple `ruum-server` replicas enforce one visitor and one per-database
//!   window together, under forced tenant row-level security and tight per-transaction timeouts
//!   (`db_pool::PUBLIC_CORE_STATEMENT_TIMEOUT` and `db_pool::PUBLIC_CORE_LOCK_TIMEOUT`).
//!
//! # Privacy and anti-probing
//!
//! - Visitor IPs are canonicalized (IPv4 alone; IPv6 by its `/64` prefix).
//! - Postgres NEVER stores a raw visitor IP address or raw user ID: every visitor `bucket_key` is
//!   a domain-separated BLAKE3 digest (`ip:<32 hex>`, `u:<32 hex>`) keyed with server secret
//!   material ([`PUBLIC_QUERY_VISITOR_KEY_PURPOSE`] through `TokenIssuer::derive_key`), so a
//!   reader of the core database or of a backup cannot enumerate the 2^32 IPv4 addresses back
//!   from a key without the server's signing key. Expired windows are deleted by
//!   `identity::sweep`.
//! - Before `authorize_public`, [`PublicQueryLimiterStore::check_visitor_pre`] enforces a local
//!   visitor cap so floods of requests for non-existent tenants or databases are stopped with
//!   `429` without writing to Postgres or revealing whether a `tenant_id` exists.
//! - After `authorize_public` confirms a real published `(tenant, database)`,
//!   [`PublicQueryLimiterStore::check_authorized`] atomically checks and increments visitor and
//!   database counters in one Postgres transaction (using conditional `ON CONFLICT ... WHERE
//!   count < $limit` upserts); if either limit is reached, the transaction rolls back so no other
//!   counter is consumed.

use crate::db_pool::{
    PUBLIC_CORE_LOCK_TIMEOUT, PUBLIC_CORE_STATEMENT_TIMEOUT, begin_tenant_with_timeout,
    map_public_timeout,
};
use crate::error::Result;
use crate::ids::{NodeId, TenantId, UserId};
use async_trait::async_trait;
use sqlx::{PgPool, Row};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Length of one public query rate-limit window (60 seconds).
pub const PUBLIC_LIMIT_WINDOW_SECS: i64 = 60;
/// Duration of one public query rate-limit window.
pub const PUBLIC_LIMIT_WINDOW: Duration = Duration::from_secs(60);

/// The `TokenIssuer::derive_key` purpose of the secret key of the visitor bucket digests
/// (review of PUBQ-2): the same on every replica with the same signing key.
pub const PUBLIC_QUERY_VISITOR_KEY_PURPOSE: &str = "ruum.pubq.visitor.v1";

/// Maximum live windows kept in an in-memory map before pruning/eviction.
const PRUNE_AT: usize = 10_000;

/// Refusal message when a visitor exceeds `per_visitor_per_minute`.
pub const VISITOR_LIMITED_MSG: &str = "too many public database queries from this visitor";
/// Refusal message when a database exceeds `per_database_per_minute`.
pub const DATABASE_LIMITED_MSG: &str = "this public database is busy; too many queries";

/// A rate-limit refusal with `Retry-After` seconds and an API error message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublicRateLimitRefusal {
    pub wait_seconds: u64,
    pub message: &'static str,
}

impl PublicRateLimitRefusal {
    pub const fn visitor(wait_seconds: u64) -> Self {
        Self {
            wait_seconds,
            message: VISITOR_LIMITED_MSG,
        }
    }

    pub const fn database(wait_seconds: u64) -> Self {
        Self {
            wait_seconds,
            message: DATABASE_LIMITED_MSG,
        }
    }
}

/// Canonical visitor key: IPv4 address (including IPv4-mapped IPv6), IPv6 `/64` prefix, or user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum VisitorKey {
    Ip(IpAddr),
    User(UserId),
}

impl VisitorKey {
    fn of_ip(ip: IpAddr) -> Self {
        match ip.to_canonical() {
            IpAddr::V6(v6) => {
                let bits = u128::from(v6) & !((1u128 << 64) - 1);
                VisitorKey::Ip(IpAddr::V6(bits.into()))
            }
            v4 => VisitorKey::Ip(v4),
        }
    }

    /// Tenant-scoped bucket key for `public_query_limits.bucket_key`: a BLAKE3 digest keyed with
    /// `key` (server secret material), so it cannot be reversed by enumerating addresses without
    /// that key. Never stores a raw IP address or user UUID in Postgres.
    fn pg_bucket_key(&self, key: &[u8; 32], tenant: TenantId) -> String {
        let mut h = blake3::Hasher::new_keyed(key);
        match self {
            VisitorKey::Ip(ip) => {
                h.update(b"ruum.pubq.ip.v1:");
                h.update(tenant.0.as_bytes());
                match ip {
                    IpAddr::V4(v4) => {
                        h.update(&[4]);
                        h.update(&v4.octets());
                    }
                    IpAddr::V6(v6) => {
                        h.update(&[6]);
                        h.update(&v6.octets());
                    }
                }
                let digest = h.finalize();
                format!("ip:{}", hex::encode(&digest.as_bytes()[..16]))
            }
            VisitorKey::User(u) => {
                h.update(b"ruum.pubq.user.v1:");
                h.update(tenant.0.as_bytes());
                h.update(u.0.as_bytes());
                let digest = h.finalize();
                format!("u:{}", hex::encode(&digest.as_bytes()[..16]))
            }
        }
    }
}

fn visitor_keys(visitor_ip: Option<IpAddr>, visitor_user: Option<UserId>) -> Vec<VisitorKey> {
    visitor_ip
        .map(VisitorKey::of_ip)
        .into_iter()
        .chain(visitor_user.map(VisitorKey::User))
        .collect()
}

/// Shared rate-limiter border for `queryPublicDatabase`.
#[async_trait]
pub trait PublicQueryLimiterStore: Send + Sync {
    /// Pre-authorization visitor check (runs before `authorize_public` so probing unknown tenants
    /// or databases never writes database rows or reveals tenant existence).
    async fn check_visitor_pre(
        &self,
        visitor_ip: Option<IpAddr>,
        visitor_user: Option<UserId>,
        per_visitor: u32,
    ) -> Result<std::result::Result<(), PublicRateLimitRefusal>>;

    /// Post-authorization check for a confirmed published `(tenant, database)`.
    ///
    /// On Postgres this atomically enforces BOTH `per_visitor` and `per_database` across all
    /// server replicas in one transaction; in memory it enforces `per_database` (since
    /// `check_visitor_pre` already counted the visitor).
    async fn check_authorized(
        &self,
        tenant: TenantId,
        database: NodeId,
        visitor_ip: Option<IpAddr>,
        visitor_user: Option<UserId>,
        per_visitor: u32,
        per_database: u32,
    ) -> Result<std::result::Result<(), PublicRateLimitRefusal>>;

    /// A limiter as another server process would have it: it shares only the durable store
    /// (Postgres) and none of this instance's in-process state. `None` when the limits live only
    /// in this process (the memory store), so there is nothing a second process could share.
    fn new_process(&self) -> Option<std::sync::Arc<dyn PublicQueryLimiterStore>> {
        None
    }
}

// ----------------------------------------------------------------------------- in-memory store

#[derive(Clone, Copy)]
struct MemWindow {
    start: Instant,
    count: u32,
}

/// Single-process in-memory implementation of [`PublicQueryLimiterStore`].
#[derive(Default)]
pub struct MemoryPublicQueryLimiter {
    visitors: Mutex<HashMap<VisitorKey, MemWindow>>,
    databases: Mutex<HashMap<(TenantId, NodeId), MemWindow>>,
}

impl MemoryPublicQueryLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    fn peek_limited<K: Eq + std::hash::Hash>(
        map: &HashMap<K, MemWindow>,
        key: &K,
        limit: u32,
        now: Instant,
    ) -> Option<u64> {
        if let Some(w) = map.get(key)
            && now.duration_since(w.start) < PUBLIC_LIMIT_WINDOW
            && w.count >= limit
        {
            let left = PUBLIC_LIMIT_WINDOW.saturating_sub(now.duration_since(w.start));
            return Some(left.as_secs().max(1));
        }
        None
    }

    fn record_hit<K: Eq + std::hash::Hash + Clone>(
        map: &mut HashMap<K, MemWindow>,
        key: K,
        now: Instant,
        evict: bool,
    ) -> bool {
        if map.len() >= PRUNE_AT && !map.contains_key(&key) {
            map.retain(|_, x| now.duration_since(x.start) < PUBLIC_LIMIT_WINDOW);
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
        let w = map.entry(key).or_insert(MemWindow {
            start: now,
            count: 0,
        });
        if now.duration_since(w.start) >= PUBLIC_LIMIT_WINDOW {
            *w = MemWindow {
                start: now,
                count: 0,
            };
        }
        w.count += 1;
        true
    }

    pub fn check_visitor_at(
        &self,
        visitor_ip: Option<IpAddr>,
        visitor_user: Option<UserId>,
        per_visitor: u32,
        now: Instant,
    ) -> std::result::Result<(), PublicRateLimitRefusal> {
        if per_visitor == 0 {
            return Err(PublicRateLimitRefusal::visitor(1));
        }
        let keys = visitor_keys(visitor_ip, visitor_user);
        let mut visitors = self.visitors.lock().unwrap_or_else(|e| e.into_inner());
        for k in &keys {
            if let Some(wait) = Self::peek_limited(&visitors, k, per_visitor, now) {
                return Err(PublicRateLimitRefusal::visitor(wait));
            }
        }
        for k in keys {
            Self::record_hit(&mut visitors, k, now, true);
        }
        Ok(())
    }

    pub fn check_database_at(
        &self,
        tenant: TenantId,
        database: NodeId,
        per_database: u32,
        now: Instant,
    ) -> std::result::Result<(), PublicRateLimitRefusal> {
        if per_database == 0 {
            return Err(PublicRateLimitRefusal::database(1));
        }
        let mut dbs = self.databases.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(wait) = Self::peek_limited(&dbs, &(tenant, database), per_database, now) {
            return Err(PublicRateLimitRefusal::database(wait));
        }
        if !Self::record_hit(&mut dbs, (tenant, database), now, false) {
            return Err(PublicRateLimitRefusal::database(1));
        }
        Ok(())
    }
}

#[async_trait]
impl PublicQueryLimiterStore for MemoryPublicQueryLimiter {
    async fn check_visitor_pre(
        &self,
        visitor_ip: Option<IpAddr>,
        visitor_user: Option<UserId>,
        per_visitor: u32,
    ) -> Result<std::result::Result<(), PublicRateLimitRefusal>> {
        Ok(self.check_visitor_at(visitor_ip, visitor_user, per_visitor, Instant::now()))
    }

    async fn check_authorized(
        &self,
        tenant: TenantId,
        database: NodeId,
        _visitor_ip: Option<IpAddr>,
        _visitor_user: Option<UserId>,
        _per_visitor: u32,
        per_database: u32,
    ) -> Result<std::result::Result<(), PublicRateLimitRefusal>> {
        Ok(self.check_database_at(tenant, database, per_database, Instant::now()))
    }
}

// ----------------------------------------------------------------------------- Postgres store

/// The local visitor pre-filter of one process: counts of the current UTC-minute window only.
///
/// Every step is O(1) per visitor key under the mutex (Kimi review of PUBQ-2, finding 3): the
/// map is cleared once when the window changes (not scanned on every request), and when it is
/// full a new key evicts the oldest key of the window from an insertion queue instead of a
/// scan for the smallest count. Evicting may forget a limited key; that only gives a visitor who
/// already sends from more than [`PRUNE_AT`] keys a new local count, and the shared Postgres
/// limit still counts every request that reaches a real database.
#[derive(Default)]
struct LocalVisitors {
    bucket: i64,
    counts: HashMap<VisitorKey, u32>,
    /// The keys of `counts` in insertion order (each key once per window).
    order: std::collections::VecDeque<VisitorKey>,
}

impl LocalVisitors {
    fn check(
        &mut self,
        keys: &[VisitorKey],
        per_visitor: u32,
        bucket: i64,
        wait: u64,
    ) -> std::result::Result<(), PublicRateLimitRefusal> {
        if self.bucket != bucket {
            self.bucket = bucket;
            self.counts.clear();
            self.order.clear();
        }
        if keys
            .iter()
            .any(|k| self.counts.get(k).is_some_and(|c| *c >= per_visitor))
        {
            return Err(PublicRateLimitRefusal::visitor(wait));
        }
        for k in keys {
            if let Some(c) = self.counts.get_mut(k) {
                *c = c.saturating_add(1);
                continue;
            }
            while self.counts.len() >= PRUNE_AT {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.counts.remove(&oldest);
            }
            self.counts.insert(*k, 1);
            self.order.push_back(*k);
        }
        Ok(())
    }
}

/// Shared Postgres-backed implementation of [`PublicQueryLimiterStore`] (`public_query_limits`,
/// migration 0041).
///
/// Every replica shares the authoritative visitor and per-database counters in Postgres while
/// keeping a UTC-minute-aligned local pre-filter for unauthenticated 404 probing floods.
pub struct PgPublicQueryLimiter {
    pool: PgPool,
    /// The secret key of the visitor bucket digests ([`PUBLIC_QUERY_VISITOR_KEY_PURPOSE`]).
    visitor_key: [u8; 32],
    /// UTC-minute-aligned local pre-filter so requests for non-existent tenants/databases never
    /// write to Postgres and cannot probe tenant existence.
    local_visitors: Mutex<LocalVisitors>,
}

impl PgPublicQueryLimiter {
    /// `visitor_key` keys the visitor bucket digests: pass
    /// `services.tokens.derive_key(PUBLIC_QUERY_VISITOR_KEY_PURPOSE)` so every replica with the
    /// same signing key computes the same buckets.
    pub fn new(pool: PgPool, visitor_key: [u8; 32]) -> Self {
        Self {
            pool,
            visitor_key,
            local_visitors: Mutex::new(LocalVisitors::default()),
        }
    }

    fn current_epoch_bucket() -> (i64, u64) {
        let now_secs = crate::now().unix_timestamp();
        let bucket = now_secs.div_euclid(PUBLIC_LIMIT_WINDOW_SECS);
        let into = now_secs.rem_euclid(PUBLIC_LIMIT_WINDOW_SECS);
        let wait = u64::try_from((PUBLIC_LIMIT_WINDOW_SECS - into).max(1)).unwrap_or(1);
        (bucket, wait)
    }

    fn check_local_visitor_pre(
        &self,
        visitor_ip: Option<IpAddr>,
        visitor_user: Option<UserId>,
        per_visitor: u32,
    ) -> std::result::Result<(), PublicRateLimitRefusal> {
        if per_visitor == 0 {
            return Err(PublicRateLimitRefusal::visitor(1));
        }
        let keys = visitor_keys(visitor_ip, visitor_user);
        if keys.is_empty() {
            return Ok(());
        }
        let (bucket, wait) = Self::current_epoch_bucket();
        self.local_visitors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .check(&keys, per_visitor, bucket, wait)
    }

    async fn try_increment(
        conn: &mut sqlx::PgConnection,
        tenant: TenantId,
        scope: &'static str,
        bucket_key: &str,
        window_start: time::OffsetDateTime,
        limit: i32,
    ) -> Result<bool> {
        let count: Option<i32> = sqlx::query_scalar(
            "insert into public_query_limits (tenant_id, scope, bucket_key, window_start, count) \
             values ($1, $2, $3, $4, 1) \
             on conflict (tenant_id, scope, bucket_key, window_start) \
             do update set count = public_query_limits.count + 1 \
             where public_query_limits.count < $5 \
             returning count",
        )
        .bind(tenant.0)
        .bind(scope)
        .bind(bucket_key)
        .bind(window_start)
        .bind(limit)
        .fetch_optional(conn)
        .await
        .map_err(|e| map_public_timeout(e.into()))?;
        Ok(count.is_some())
    }
}

#[async_trait]
impl PublicQueryLimiterStore for PgPublicQueryLimiter {
    async fn check_visitor_pre(
        &self,
        visitor_ip: Option<IpAddr>,
        visitor_user: Option<UserId>,
        per_visitor: u32,
    ) -> Result<std::result::Result<(), PublicRateLimitRefusal>> {
        Ok(self.check_local_visitor_pre(visitor_ip, visitor_user, per_visitor))
    }

    async fn check_authorized(
        &self,
        tenant: TenantId,
        database: NodeId,
        visitor_ip: Option<IpAddr>,
        visitor_user: Option<UserId>,
        per_visitor: u32,
        per_database: u32,
    ) -> Result<std::result::Result<(), PublicRateLimitRefusal>> {
        if per_visitor == 0 {
            return Ok(Err(PublicRateLimitRefusal::visitor(1)));
        }
        if per_database == 0 {
            return Ok(Err(PublicRateLimitRefusal::database(1)));
        }
        let per_visitor_i32 = i32::try_from(per_visitor).unwrap_or(i32::MAX);
        let per_database_i32 = i32::try_from(per_database).unwrap_or(i32::MAX);

        let mut tx = begin_tenant_with_timeout(
            &self.pool,
            tenant,
            PUBLIC_CORE_STATEMENT_TIMEOUT,
            PUBLIC_CORE_LOCK_TIMEOUT,
        )
        .await
        .map_err(map_public_timeout)?;

        // Compute the aligned fixed window and Retry-After from Postgres's own clock so clock
        // skew between server replicas cannot split or drift a window.
        let win_row = sqlx::query(
            "select to_timestamp(floor(extract(epoch from now()) / $1) * $1) as ws, \
                    greatest(1, ceil($1 - (extract(epoch from now()) \
                        - floor(extract(epoch from now()) / $1) * $1))::bigint) as wait_secs",
        )
        .bind(PUBLIC_LIMIT_WINDOW_SECS as f64)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| map_public_timeout(e.into()))?;
        let window_start: time::OffsetDateTime = win_row.try_get("ws")?;
        let wait_secs = u64::try_from(win_row.try_get::<i64, _>("wait_secs")?).unwrap_or(1);

        // Sort visitor keys deterministically before acquiring row locks to prevent deadlocks.
        let mut vkeys: Vec<String> = visitor_keys(visitor_ip, visitor_user)
            .into_iter()
            .map(|k| k.pg_bucket_key(&self.visitor_key, tenant))
            .collect();
        vkeys.sort();
        vkeys.dedup();

        for key in &vkeys {
            if !Self::try_increment(
                &mut tx,
                tenant,
                "visitor",
                key,
                window_start,
                per_visitor_i32,
            )
            .await?
            {
                // Roll back so neither another visitor bucket nor the database bucket is consumed.
                tx.rollback().await?;
                return Ok(Err(PublicRateLimitRefusal::visitor(wait_secs)));
            }
        }

        let db_key = format!("db:{}", database.0);
        if !Self::try_increment(
            &mut tx,
            tenant,
            "database",
            &db_key,
            window_start,
            per_database_i32,
        )
        .await?
        {
            tx.rollback().await?;
            return Ok(Err(PublicRateLimitRefusal::database(wait_secs)));
        }

        tx.commit()
            .await
            .map_err(|e| map_public_timeout(e.into()))?;
        Ok(Ok(()))
    }

    fn new_process(&self) -> Option<std::sync::Arc<dyn PublicQueryLimiterStore>> {
        Some(std::sync::Arc::new(Self::new(
            self.pool.clone(),
            self.visitor_key,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use uuid::Uuid;

    /// The visitor digest key of the Postgres tests (every "server" of a test shares it, as
    /// replicas with one signing key do).
    const TEST_VISITOR_KEY: [u8; 32] = [7; 32];

    /// The visitor bucket digest is keyed (review of PUBQ-2): without the server key, the same
    /// address does not give the same bucket, so enumerating IPv4 addresses does not reverse it.
    #[test]
    fn visitor_bucket_keys_depend_on_the_secret_key() {
        let tenant = TenantId(Uuid::from_u128(1));
        let other_tenant = TenantId(Uuid::from_u128(2));
        let ip = VisitorKey::of_ip("203.0.113.7".parse().unwrap());
        let user = VisitorKey::User(UserId(Uuid::from_u128(3)));
        let k1 = [1u8; 32];
        let k2 = [2u8; 32];
        for v in [ip, user] {
            let a = v.pg_bucket_key(&k1, tenant);
            assert_eq!(a, v.pg_bucket_key(&k1, tenant), "stable under one key");
            assert_ne!(
                a,
                v.pg_bucket_key(&k2, tenant),
                "another key gives another bucket"
            );
            assert_ne!(a, v.pg_bucket_key(&k1, other_tenant), "tenant-scoped");
            assert!(!a.contains("203.0.113.7"));
        }
        // The unkeyed digest of the address (what a reader without the key could compute) is
        // not the stored bucket.
        let mut unkeyed = blake3::Hasher::new();
        unkeyed.update(b"ruum.pubq.ip.v1:");
        unkeyed.update(tenant.0.as_bytes());
        unkeyed.update(&[4]);
        unkeyed.update(&[203, 0, 113, 7]);
        let unkeyed = format!("ip:{}", hex::encode(&unkeyed.finalize().as_bytes()[..16]));
        assert_ne!(ip.pg_bucket_key(&k1, tenant), unkeyed);
    }

    /// The local pre-filter of the Postgres store stays bounded and correct when full (Kimi
    /// review of PUBQ-2, finding 3): a limited key is refused, a flood of new keys never grows
    /// the map past its cap, and a new window starts empty.
    #[test]
    fn the_local_visitor_prefilter_is_bounded_and_resets_per_window() {
        let ip = |n: u32| VisitorKey::of_ip(IpAddr::V6(((u128::from(n)) << 64).into()));
        let mut l = LocalVisitors::default();
        let me = [ip(0)];
        assert!(l.check(&me, 2, 10, 5).is_ok());
        assert!(l.check(&me, 2, 10, 5).is_ok());
        assert_eq!(
            l.check(&me, 2, 10, 5),
            Err(PublicRateLimitRefusal::visitor(5))
        );
        // A flood of distinct /64 prefixes fills the map to its cap and no further.
        for n in 1..(PRUNE_AT as u32 * 2) {
            assert!(l.check(&[ip(n)], 2, 10, 5).is_ok());
            assert!(l.counts.len() <= PRUNE_AT && l.order.len() <= PRUNE_AT);
        }
        // The newest keys keep their counts while the map is full.
        let last = [ip(PRUNE_AT as u32 * 2 - 1)];
        assert!(l.check(&last, 2, 10, 5).is_ok());
        assert!(l.check(&last, 2, 10, 5).is_err());
        // A new window starts empty.
        assert!(l.check(&last, 2, 11, 60).is_ok());
        assert_eq!(l.counts.len(), 1);
    }

    // The in-memory tests of V-1b (moved from `ruum-api::limits` with the limiter, card PUBQ-2).

    /// The order of the handler: the visitor first, the database after the lookup.
    #[allow(clippy::too_many_arguments)]
    fn check(
        l: &MemoryPublicQueryLimiter,
        ip: Option<IpAddr>,
        user: Option<UserId>,
        t: TenantId,
        db: NodeId,
        per_visitor: u32,
        per_database: u32,
        now: Instant,
    ) -> std::result::Result<(), PublicRateLimitRefusal> {
        l.check_visitor_at(ip, user, per_visitor, now)?;
        l.check_database_at(t, db, per_database, now)
    }

    #[test]
    fn public_query_limiter_enforces_visitor_and_database_limits_independently() {
        let limiter = MemoryPublicQueryLimiter::default();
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
        assert!(err.message.contains("visitor"), "got {err:?}");
        // ip2 still gets db1's 3rd slot.
        assert!(check(l, Some(ip2), None, t, db1, 2, 3, now).is_ok());
        // ip3 now hits db1's per-database limit.
        let err = check(l, Some(ip3), None, t, db1, 2, 3, now).unwrap_err();
        assert!(err.message.contains("database"), "got {err:?}");
        // Another database (db2) is unaffected for ip3.
        assert!(check(l, Some(ip3), None, t, db2, 2, 3, now).is_ok());
        // Signed-in user limit holds even when IP changes.
        // (Fresh IPs: ip2 and ip3 already used their one request under a cap of 1.)
        let u = UserId::new();
        let ip4: IpAddr = "203.0.113.13".parse().unwrap();
        let ip5: IpAddr = "203.0.113.14".parse().unwrap();
        assert!(check(l, Some(ip4), Some(u), t, db2, 1, 5, now).is_ok());
        let err = check(l, Some(ip5), Some(u), t, db2, 1, 5, now).unwrap_err();
        assert!(err.message.contains("visitor"), "got {err:?}");
        // After the window passes, limits reset.
        assert!(check(l, Some(ip1), None, t, db1, 2, 3, now + PUBLIC_LIMIT_WINDOW).is_ok());
    }

    /// Review of V-1b, required change 1: the addresses of one IPv6 /64 share one window; an
    /// IPv4 address mapped into IPv6 counts as the IPv4 address.
    #[test]
    fn public_query_visitors_count_by_ipv6_prefix() {
        let l = MemoryPublicQueryLimiter::default();
        let now = Instant::now();
        let a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:ffff:ffff:ffff:fffe".parse().unwrap();
        let other: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert!(l.check_visitor_at(Some(a), None, 2, now).is_ok());
        assert!(l.check_visitor_at(Some(b), None, 2, now).is_ok());
        assert!(l.check_visitor_at(Some(b), None, 2, now).is_err());
        assert!(l.check_visitor_at(Some(other), None, 2, now).is_ok());

        let v4: IpAddr = "203.0.113.20".parse().unwrap();
        let mapped: IpAddr = "::ffff:203.0.113.20".parse().unwrap();
        let v4_next: IpAddr = "203.0.113.21".parse().unwrap();
        assert!(l.check_visitor_at(Some(v4), None, 1, now).is_ok());
        assert!(l.check_visitor_at(Some(mapped), None, 1, now).is_err());
        assert!(l.check_visitor_at(Some(v4_next), None, 1, now).is_ok());
    }

    /// Review of V-1b, required change 1: a flood of other database keys never resets the
    /// window of a live database; a full table refuses new databases instead.
    #[test]
    fn a_flood_of_database_keys_does_not_reset_a_live_window() {
        let l = MemoryPublicQueryLimiter::default();
        let t = TenantId::new();
        let target = NodeId::new();
        let now = Instant::now();
        for _ in 0..3 {
            assert!(l.check_database_at(t, target, 3, now).is_ok());
        }
        assert!(l.check_database_at(t, target, 3, now).is_err());
        let mut refused = 0;
        for i in 0..(PRUNE_AT + 50) {
            let at = now + Duration::from_millis(1 + (i as u64 % 100));
            if l.check_database_at(TenantId::new(), NodeId::new(), 3, at)
                .is_err()
            {
                refused += 1;
            }
        }
        assert!(refused > 0, "a full table refuses new databases");
        let err = l
            .check_database_at(t, target, 3, now + Duration::from_millis(200))
            .unwrap_err();
        assert!(err.message.contains("database"), "got {err:?}");
        // The window of the target ends on time, and its key has a place again.
        assert!(
            l.check_database_at(t, target, 3, now + PUBLIC_LIMIT_WINDOW)
                .is_ok()
        );
    }

    async fn seed_tenant(pool: &PgPool) -> TenantId {
        let tid = TenantId::new();
        let uid = Uuid::now_v7();
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "insert into tenants (id, name, kind, created_kind, created_by) \
             values ($1, 'pubq2-test', 'personal', 'user', $2)",
        )
        .bind(tid.0)
        .bind(uid)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        tid
    }

    async fn run_call(
        limiter: &dyn PublicQueryLimiterStore,
        tenant: TenantId,
        db: NodeId,
        ip: Option<IpAddr>,
        user: Option<UserId>,
        per_visitor: u32,
        per_database: u32,
    ) -> std::result::Result<(), PublicRateLimitRefusal> {
        limiter
            .check_visitor_pre(ip, user, per_visitor)
            .await
            .unwrap()?;
        limiter
            .check_authorized(tenant, db, ip, user, per_visitor, per_database)
            .await
            .unwrap()
    }

    /// Waits until both the local clock and Postgres's clock have at least 10 seconds left in
    /// the current 60-second rate-limit window, so a test does not straddle a minute boundary
    /// (backlog T-551).
    async fn wait_away_from_minute_boundary(pool: &PgPool) {
        loop {
            let local_into = crate::now()
                .unix_timestamp()
                .rem_euclid(PUBLIC_LIMIT_WINDOW_SECS);
            let pg_epoch: f64 = sqlx::query_scalar("select extract(epoch from now())::float8")
                .fetch_one(pool)
                .await
                .unwrap();
            let pg_into = (pg_epoch.floor() as i64).rem_euclid(PUBLIC_LIMIT_WINDOW_SECS);
            let into = local_into.max(pg_into);
            if into < PUBLIC_LIMIT_WINDOW_SECS - 10 {
                return;
            }
            let wait = u64::try_from(PUBLIC_LIMIT_WINDOW_SECS - into).unwrap_or(1);
            tokio::time::sleep(Duration::from_millis(wait * 1000 + 100)).await;
        }
    }

    /// T-250: two independent server processes (two separate `PgPublicQueryLimiter` instances
    /// sharing only Postgres) enforce one visitor window and one per-database window together,
    /// handle IPv6 /64 prefixes and signed-in users across servers, and store no raw IP/user ID.
    #[sqlx::test(migrations = "../../migrations")]
    async fn two_servers_share_visitor_and_database_limits_in_postgres(pool: PgPool) {
        wait_away_from_minute_boundary(&pool).await;
        let tenant = seed_tenant(&pool).await;
        let db1 = NodeId::new();
        let db2 = NodeId::new();
        let server_a = PgPublicQueryLimiter::new(pool.clone(), TEST_VISITOR_KEY);
        let server_b = PgPublicQueryLimiter::new(pool.clone(), TEST_VISITOR_KEY);

        let ip1: IpAddr = "203.0.113.10".parse().unwrap();
        let ip2: IpAddr = "203.0.113.11".parse().unwrap();
        let ip3: IpAddr = "203.0.113.12".parse().unwrap();

        // Visitor cap = 2, database cap = 3, split across server A and server B.
        assert!(
            run_call(&server_a, tenant, db1, Some(ip1), None, 2, 3)
                .await
                .is_ok()
        );
        assert!(
            run_call(&server_b, tenant, db1, Some(ip1), None, 2, 3)
                .await
                .is_ok()
        );
        // 3rd call from ip1 hits server B: refused by shared visitor limit without using db1's 3rd slot.
        let err = run_call(&server_b, tenant, db1, Some(ip1), None, 2, 3)
            .await
            .unwrap_err();
        assert_eq!(err.message, VISITOR_LIMITED_MSG);
        assert!(err.wait_seconds >= 1);

        // ip2 on server A still gets db1's 3rd slot.
        assert!(
            run_call(&server_a, tenant, db1, Some(ip2), None, 2, 3)
                .await
                .is_ok()
        );

        // ip3 on server B hits db1's shared per-database limit (3/3 already used across A+B).
        let err = run_call(&server_b, tenant, db1, Some(ip3), None, 2, 3)
            .await
            .unwrap_err();
        assert_eq!(err.message, DATABASE_LIMITED_MSG);

        // Another database (db2) is unaffected for ip3 on server A.
        assert!(
            run_call(&server_a, tenant, db2, Some(ip3), None, 2, 3)
                .await
                .is_ok()
        );

        // Signed-in user limit holds across two servers even when client IP changes.
        let user = UserId::new();
        let ip4: IpAddr = "203.0.113.13".parse().unwrap();
        let ip5: IpAddr = "203.0.113.14".parse().unwrap();
        assert!(
            run_call(&server_a, tenant, db2, Some(ip4), Some(user), 1, 10)
                .await
                .is_ok()
        );
        let err = run_call(&server_b, tenant, db2, Some(ip5), Some(user), 1, 10)
            .await
            .unwrap_err();
        assert_eq!(err.message, VISITOR_LIMITED_MSG);

        // IPv6 /64 prefix shares one visitor window across server A and server B.
        let v6a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let v6b: IpAddr = "2001:db8:1:2:ffff::9".parse().unwrap();
        assert!(
            run_call(&server_a, tenant, db2, Some(v6a), None, 1, 10)
                .await
                .is_ok()
        );
        let err = run_call(&server_b, tenant, db2, Some(v6b), None, 1, 10)
            .await
            .unwrap_err();
        assert_eq!(err.message, VISITOR_LIMITED_MSG);

        // Privacy check: no raw IP address or raw UserId UUID is stored in `public_query_limits`.
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let keys: Vec<String> = sqlx::query_scalar("select bucket_key from public_query_limits")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        assert!(!keys.is_empty());
        for k in &keys {
            assert!(!k.contains("203.0.113"), "raw IPv4 leaked in {k}");
            assert!(!k.contains("2001:db8"), "raw IPv6 leaked in {k}");
            assert!(!k.contains(&user.0.to_string()), "raw UserId leaked in {k}");
        }
    }

    /// T-250 concurrency: 20 simultaneous requests across two servers with `per_database = 5`
    /// allow strictly 5 and refuse 15 (atomic conditional upsert, no TOCTOU race).
    #[sqlx::test(migrations = "../../migrations")]
    async fn concurrent_requests_across_two_servers_never_exceed_limit(pool: PgPool) {
        let tenant = seed_tenant(&pool).await;
        let server_a = Arc::new(PgPublicQueryLimiter::new(pool.clone(), TEST_VISITOR_KEY));
        let server_b = Arc::new(PgPublicQueryLimiter::new(pool.clone(), TEST_VISITOR_KEY));

        for attempt in 0..2 {
            wait_away_from_minute_boundary(&pool).await;
            let db = NodeId::new();
            let mut tasks = Vec::new();
            for i in 0..20u8 {
                let srv = if i % 2 == 0 {
                    server_a.clone()
                } else {
                    server_b.clone()
                };
                let ip: IpAddr = format!("198.51.100.{}", i + 1).parse().unwrap();
                tasks.push(tokio::spawn(async move {
                    run_call(srv.as_ref(), tenant, db, Some(ip), None, 10, 5)
                        .await
                        .is_ok()
                }));
            }
            let mut allowed = 0usize;
            for t in tasks {
                if t.await.unwrap() {
                    allowed += 1;
                }
            }
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("set local ruum.system = 'on'")
                .execute(&mut *tx)
                .await
                .unwrap();
            let counts: Vec<i32> = sqlx::query_scalar(
                "select count from public_query_limits \
                 where tenant_id = $1 and scope = 'database' and bucket_key = $2",
            )
            .bind(tenant.0)
            .bind(format!("db:{}", db.0))
            .fetch_all(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
            assert!(!counts.is_empty());
            for c in &counts {
                assert!(*c <= 5, "a single window allowed {c} > 5 requests");
            }
            if counts.len() == 1 {
                assert_eq!(allowed, 5, "strictly 5 of 20 concurrent requests may pass");
                return;
            }
            assert_eq!(
                attempt, 0,
                "requests crossed a minute boundary on both attempts ({counts:?})"
            );
        }
    }

    /// T-250 tenant isolation: two tenants' counters never interfere, even with FORCE RLS off.
    #[sqlx::test(migrations = "../../migrations")]
    async fn postgres_public_query_limits_are_isolated_per_tenant(pool: PgPool) {
        wait_away_from_minute_boundary(&pool).await;
        let tenant_a = seed_tenant(&pool).await;
        let tenant_b = seed_tenant(&pool).await;
        sqlx::query("alter table public_query_limits no force row level security")
            .execute(&pool)
            .await
            .unwrap();

        let limiter = PgPublicQueryLimiter::new(pool.clone(), TEST_VISITOR_KEY);
        let db = NodeId::new();
        let ip: IpAddr = "203.0.113.50".parse().unwrap();

        assert!(
            run_call(&limiter, tenant_a, db, Some(ip), None, 1, 1)
                .await
                .is_ok()
        );
        assert!(
            run_call(&limiter, tenant_a, db, Some(ip), None, 1, 1)
                .await
                .is_err()
        );

        // Tenant B on a second replica (fresh local pre-filter) is completely unaffected by A.
        let limiter_b = PgPublicQueryLimiter::new(pool.clone(), TEST_VISITOR_KEY);
        assert!(
            run_call(&limiter_b, tenant_b, db, Some(ip), None, 1, 1)
                .await
                .is_ok()
        );
    }
}
