//! Partner API key lookup, cache and per-key rate limiter at the gateway edge (card B-3a;
//! `docs/STEP3.md` "System lookups" and "Apps calling apps"; migration 0034; decision 0006-1).
//!
//! The gateway holds no tenant keys and no general system access:
//! - [`PartnerKeyLookup`] resolves a key's 32-byte SHA-256 hash to `(tenant_id, key_id)` only
//!   through `ruum_partner_key_lookup` (migration 0034, `SECURITY DEFINER`, executable only by
//!   `ruum_gateway`).
//! - [`PartnerKeyCache`] keeps lookup answers for at most [`crate::core_api::CHECK_TTL`] (3 s;
//!   1 s for misses). [`crate::Gateway::invalidate_partner_key`] drops an entry at once, but in
//!   production nothing calls it yet: the gateway has no journal feed, so a revoked key stops
//!   within `CHECK_TTL` plus one request (the immediate path is a test hook until a gateway
//!   journal subscription is built).
//! - [`PartnerRateLimiter`] enforces each key's `rate_limit_per_minute` (fixed 1-minute window
//!   per key ID).

use crate::cache::LruTtlMap;
use crate::core_api::{CACHE_MAX, CHECK_TTL, REFUSAL_TTL};
use async_trait::async_trait;
use ruum_core::TenantId;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The only values returned by the narrow system lookup `ruum_partner_key_lookup`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedPartnerKey {
    pub tenant_id: TenantId,
    pub key_id: Uuid,
}

/// Narrow system lookup "partner key hash to `(tenant_id, key_id)`".
#[async_trait]
pub trait PartnerKeyLookup: Send + Sync {
    async fn lookup(&self, key_hash: [u8; 32]) -> ruum_core::Result<Option<ResolvedPartnerKey>>;
}

/// Postgres implementation calling `ruum_partner_key_lookup($1)` as the gateway's role.
pub struct PgPartnerKeyLookup {
    pool: sqlx::PgPool,
}

impl PgPartnerKeyLookup {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl PartnerKeyLookup for PgPartnerKeyLookup {
    async fn lookup(&self, key_hash: [u8; 32]) -> ruum_core::Result<Option<ResolvedPartnerKey>> {
        let row: Option<(Uuid, Uuid)> =
            sqlx::query_as("select tenant_id, key_id from ruum_partner_key_lookup($1)")
                .bind(key_hash.as_slice())
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(tenant_id, key_id)| ResolvedPartnerKey {
            tenant_id: TenantId(tenant_id),
            key_id,
        }))
    }
}

/// Lookup that knows no partner keys (default when not configured).
#[derive(Default)]
pub struct NoPartnerKeys;

#[async_trait]
impl PartnerKeyLookup for NoPartnerKeys {
    async fn lookup(&self, _key_hash: [u8; 32]) -> ruum_core::Result<Option<ResolvedPartnerKey>> {
        Ok(None)
    }
}

/// In-memory lookup for tests and the T-6 world.
#[derive(Default)]
pub struct MemoryPartnerKeyLookup {
    keys: Mutex<HashMap<[u8; 32], ResolvedPartnerKey>>,
    lookups: std::sync::atomic::AtomicUsize,
}

impl MemoryPartnerKeyLookup {
    /// How many lookups reached this store (tests: a malformed key must never reach it).
    pub fn lookups(&self) -> usize {
        self.lookups.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn insert(&self, key_hash: [u8; 32], resolved: ResolvedPartnerKey) {
        self.keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key_hash, resolved);
    }

    pub fn remove_hash(&self, key_hash: &[u8; 32]) {
        self.keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key_hash);
    }

    pub fn remove_key(&self, tenant_id: TenantId, key_id: Uuid) {
        self.keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, v| !(v.tenant_id == tenant_id && v.key_id == key_id));
    }
}

#[async_trait]
impl PartnerKeyLookup for MemoryPartnerKeyLookup {
    async fn lookup(&self, key_hash: [u8; 32]) -> ruum_core::Result<Option<ResolvedPartnerKey>> {
        self.lookups
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(self
            .keys
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key_hash)
            .copied())
    }
}

/// Short-lived bounded LRU cache over [`PartnerKeyLookup`], bounded to at most 5 s (`CHECK_TTL` =
/// 3 s; backlog G1A-3: a full cache drops its oldest entries and is never emptied at once).
pub struct PartnerKeyCache {
    inner: Arc<dyn PartnerKeyLookup>,
    entries: LruTtlMap<[u8; 32], Option<ResolvedPartnerKey>>,
}

impl PartnerKeyCache {
    pub fn new(inner: Arc<dyn PartnerKeyLookup>) -> Self {
        Self::with_max(inner, CACHE_MAX)
    }

    pub fn with_max(inner: Arc<dyn PartnerKeyLookup>, max: usize) -> Self {
        Self {
            inner,
            entries: LruTtlMap::new(max),
        }
    }

    /// Returns a live cached lookup answer without hitting the database.
    pub fn get_cached(&self, key_hash: [u8; 32]) -> Option<Option<ResolvedPartnerKey>> {
        self.entries.get(&key_hash)
    }

    pub async fn lookup(
        &self,
        key_hash: [u8; 32],
    ) -> ruum_core::Result<Option<ResolvedPartnerKey>> {
        if let Some(value) = self.entries.get(&key_hash) {
            return Ok(value);
        }
        let asked = Instant::now();
        let epoch = self.entries.epoch();
        let value = self.inner.lookup(key_hash).await?;
        let ttl = if value.is_some() {
            CHECK_TTL
        } else {
            REFUSAL_TTL
        };
        self.entries
            .put_checked(key_hash, value, ttl.min(Duration::from_secs(5)), asked, epoch);
        Ok(value)
    }

    /// Forgets cached entries for `(tenant_id, key_id)` (on `app.api_key_revoked`).
    pub fn invalidate_key(&self, tenant_id: TenantId, key_id: Uuid) {
        self.entries
            .retain(|_, v| !v.is_some_and(|v| v.tenant_id == tenant_id && v.key_id == key_id));
    }

    /// Forgets cached entries for every key of `tenant_id`.
    pub fn invalidate_tenant(&self, tenant_id: TenantId) {
        self.entries
            .retain(|_, v| !v.is_some_and(|v| v.tenant_id == tenant_id));
    }

    pub fn invalidate_all(&self) {
        self.entries.clear();
    }
}

/// The length of a partner key rate-limit window (1 minute).
pub const RATE_WINDOW: Duration = Duration::from_secs(60);
/// The most keys with a live window in one gateway process (about 50 bytes each).
pub const RATE_PRUNE_AT: usize = 50_000;

#[derive(Clone, Copy)]
struct RateWindow {
    start: Instant,
    count: u32,
}

/// Fixed 1-minute per-key rate limiter for partner API keys.
#[derive(Default)]
pub struct PartnerRateLimiter {
    windows: Mutex<HashMap<Uuid, RateWindow>>,
}

impl PartnerRateLimiter {
    /// Counts one request for `key_id` against `limit` requests per minute.
    /// Returns `None` when allowed, or `Some(retry_after_seconds)` when over the limit.
    pub fn hit(&self, key_id: Uuid, limit: u32) -> Option<u64> {
        self.hit_at(key_id, limit, Instant::now())
    }

    /// Same as [`Self::hit`] at a given clock instant (for deterministic unit tests).
    pub fn hit_at(&self, key_id: Uuid, limit: u32, now: Instant) -> Option<u64> {
        if limit == 0 {
            return Some(RATE_WINDOW.as_secs());
        }
        let mut w = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        if w.len() >= RATE_PRUNE_AT && !w.contains_key(&key_id) {
            w.retain(|_, x| now.duration_since(x.start) < RATE_WINDOW);
            // Never drop a live counter: that would reset keys that are over their limit (Kimi
            // review of B-3a, finding 3). When every slot holds a live window, a key without one
            // waits until a window ends (fail closed).
            if w.len() >= RATE_PRUNE_AT {
                let oldest = w.values().map(|x| x.start).min().unwrap_or(now);
                let left = RATE_WINDOW.saturating_sub(now.duration_since(oldest));
                return Some(left.as_secs().max(1));
            }
        }
        let x = w.entry(key_id).or_insert(RateWindow {
            start: now,
            count: 0,
        });
        if now.duration_since(x.start) >= RATE_WINDOW {
            *x = RateWindow {
                start: now,
                count: 0,
            };
        }
        if x.count >= limit {
            let left = RATE_WINDOW.saturating_sub(now.duration_since(x.start));
            return Some(left.as_secs().max(1));
        }
        x.count += 1;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limiter_enforces_per_key_and_resets_after_a_minute() {
        let limiter = PartnerRateLimiter::default();
        let k1 = Uuid::now_v7();
        let k2 = Uuid::now_v7();
        let t0 = Instant::now();

        assert_eq!(limiter.hit_at(k1, 2, t0), None);
        assert_eq!(limiter.hit_at(k1, 2, t0), None);
        let retry = limiter.hit_at(k1, 2, t0);
        assert!(retry.is_some_and(|s| (1..=60).contains(&s)));

        // Another key has its own window.
        assert_eq!(limiter.hit_at(k2, 1, t0), None);
        assert!(limiter.hit_at(k2, 1, t0).is_some());

        // After 60 s the window resets.
        assert_eq!(limiter.hit_at(k1, 2, t0 + RATE_WINDOW), None);
    }

    #[test]
    fn a_full_rate_limiter_keeps_live_counters_and_refuses_new_keys() {
        let limiter = PartnerRateLimiter::default();
        let t0 = Instant::now();
        let over = Uuid::now_v7();
        assert_eq!(limiter.hit_at(over, 1, t0), None);
        assert!(limiter.hit_at(over, 1, t0).is_some());
        for _ in 1..RATE_PRUNE_AT {
            assert_eq!(limiter.hit_at(Uuid::now_v7(), 10, t0), None);
        }
        // Full: a new key is refused, and the key over its limit stays refused.
        assert!(limiter.hit_at(Uuid::now_v7(), 10, t0).is_some());
        assert!(limiter.hit_at(over, 1, t0).is_some());
        // When the windows end, slots free up again.
        assert_eq!(limiter.hit_at(Uuid::now_v7(), 10, t0 + RATE_WINDOW), None);
        assert_eq!(limiter.hit_at(over, 1, t0 + RATE_WINDOW), None);
    }

    #[tokio::test]
    async fn lookup_cache_forgets_invalidated_keys() {
        let mem = Arc::new(MemoryPartnerKeyLookup::default());
        let cache = PartnerKeyCache::new(mem.clone());
        let hash = [9u8; 32];
        let resolved = ResolvedPartnerKey {
            tenant_id: TenantId::new(),
            key_id: Uuid::now_v7(),
        };
        mem.insert(hash, resolved);
        assert_eq!(cache.lookup(hash).await.unwrap(), Some(resolved));
        mem.remove_hash(&hash);
        // Still cached briefly.
        assert_eq!(cache.lookup(hash).await.unwrap(), Some(resolved));
        // Invalidating the key forgets it immediately.
        cache.invalidate_key(resolved.tenant_id, resolved.key_id);
        assert_eq!(cache.lookup(hash).await.unwrap(), None);
    }

    /// Backlog G1A-3: a full partner-key cache drops old entries and is never emptied at once.
    #[tokio::test]
    async fn a_full_partner_key_cache_drops_old_entries_and_never_clears_at_once() {
        let mem = Arc::new(MemoryPartnerKeyLookup::default());
        let cache = PartnerKeyCache::with_max(mem.clone(), 4);
        let hot = [1u8; 32];
        let resolved = ResolvedPartnerKey {
            tenant_id: TenantId::new(),
            key_id: Uuid::now_v7(),
        };
        mem.insert(hot, resolved);
        assert_eq!(cache.lookup(hot).await.unwrap(), Some(resolved));
        assert_eq!(mem.lookups(), 1);

        for i in 2u8..22 {
            assert_eq!(cache.lookup([i; 32]).await.unwrap(), None);
            assert_eq!(cache.lookup(hot).await.unwrap(), Some(resolved));
        }
        // 1 for hot + 20 for cold; hot was never dropped.
        assert_eq!(mem.lookups(), 21);
        assert_eq!(cache.entries.len(), 4);
    }

    /// Rule 4: a late partner-key hash lookup from before invalidation must not repopulate cache.
    #[tokio::test]
    async fn late_partner_key_lookup_from_before_invalidation_is_not_stored() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::sync::Notify;

        struct GatedPartner {
            entered: Notify,
            release: Notify,
            value: Mutex<Option<ResolvedPartnerKey>>,
            calls: AtomicUsize,
        }

        #[async_trait]
        impl PartnerKeyLookup for GatedPartner {
            async fn lookup(
                &self,
                _key_hash: [u8; 32],
            ) -> ruum_core::Result<Option<ResolvedPartnerKey>> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                let v = *self.value.lock().unwrap();
                if n == 0 {
                    self.entered.notify_one();
                    self.release.notified().await;
                }
                Ok(v)
            }
        }

        let resolved = ResolvedPartnerKey {
            tenant_id: TenantId::new(),
            key_id: Uuid::now_v7(),
        };
        let lookup = Arc::new(GatedPartner {
            entered: Notify::new(),
            release: Notify::new(),
            value: Mutex::new(Some(resolved)),
            calls: AtomicUsize::new(0),
        });
        let cache = Arc::new(PartnerKeyCache::new(lookup.clone()));
        let hash = [7u8; 32];

        let cache_bg = cache.clone();
        let inflight = tokio::spawn(async move { cache_bg.lookup(hash).await.unwrap() });
        lookup.entered.notified().await;

        *lookup.value.lock().unwrap() = None;
        cache.invalidate_key(resolved.tenant_id, resolved.key_id);

        lookup.release.notify_one();
        assert_eq!(inflight.await.unwrap(), Some(resolved));
        assert_eq!(cache.get_cached(hash), None);
        assert_eq!(cache.lookup(hash).await.unwrap(), None);
        assert_eq!(lookup.calls.load(Ordering::SeqCst), 2);
    }
}
