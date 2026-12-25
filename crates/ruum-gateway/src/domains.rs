//! Custom domains in the app gateway (card W-5; `docs/STEP3.md` "System lookups"; migration 0038).
//!
//! [`CustomDomainLookup`] is the narrow system lookup "custom domain to app": on Postgres
//! ([`PgCustomDomainLookup`]) it calls `ruum_app_domain_lookup(p_host text)` as the gateway's
//! database role, returning only `(tenant_id, app_node_id)` for a host in state `active` whose
//! app is not in the trash. Pending and failed rows are never returned.
//!
//! [`CustomDomainCache`] keeps answers for at most [`crate::host::HOST_TTL`] (<= 5 s). That TTL is
//! the bound of a removal in production: the gateway has no journal consumer yet, so nothing calls
//! [`CustomDomainCache::invalidate_event`] outside tests (review of W-5, change 2). The method maps
//! journal events (`app.domain_removed`, `app.domain_added`, `node.trashed`, `node.purged`,
//! `app.deployed`, `app.rolled_back`) to invalidations for a future journal feed.

use crate::cache::LruTtlMap;
use crate::host::{HOST_CACHE_MAX, HOST_TTL};
use async_trait::async_trait;
use ruum_core::apps::domains::DomainStore;
use ruum_core::journal::EventType;
use ruum_core::{NodeId, TenantId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

/// What an `active` custom domain resolves to: the only values `ruum_app_domain_lookup` returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedDomain {
    pub tenant_id: TenantId,
    pub app_id: NodeId,
}

/// The narrow system lookup "custom domain to app".
#[async_trait]
pub trait CustomDomainLookup: Send + Sync {
    /// Returns `(tenant_id, app_id)` iff `host` (already lower-cased, no trailing dot) is an
    /// `active` custom domain of a non-trashed app.
    async fn lookup(&self, host: &str) -> ruum_core::Result<Option<ResolvedDomain>>;
}

/// Lookup that never resolves any custom host (default when custom domains are not wired).
pub struct NoCustomDomains;

#[async_trait]
impl CustomDomainLookup for NoCustomDomains {
    async fn lookup(&self, _host: &str) -> ruum_core::Result<Option<ResolvedDomain>> {
        Ok(None)
    }
}

/// The lookup through `ruum_app_domain_lookup(text)`, as the gateway's database role.
pub struct PgCustomDomainLookup {
    pool: sqlx::PgPool,
}

impl PgCustomDomainLookup {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl CustomDomainLookup for PgCustomDomainLookup {
    async fn lookup(&self, host: &str) -> ruum_core::Result<Option<ResolvedDomain>> {
        let row: Option<(Uuid, Uuid)> =
            sqlx::query_as("select tenant_id, app_node_id from ruum_app_domain_lookup($1)")
                .bind(host)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(t, a)| ResolvedDomain {
            tenant_id: TenantId(t),
            app_id: NodeId(a),
        }))
    }
}

/// Lookup backed directly by a [`DomainStore`] (for in-memory integration tests).
pub struct StoreCustomDomainLookup {
    store: Arc<dyn DomainStore>,
}

impl StoreCustomDomainLookup {
    pub fn new(store: Arc<dyn DomainStore>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl CustomDomainLookup for StoreCustomDomainLookup {
    async fn lookup(&self, host: &str) -> ruum_core::Result<Option<ResolvedDomain>> {
        Ok(self
            .store
            .lookup_active(host)
            .await?
            .map(|(tenant_id, app_id)| ResolvedDomain { tenant_id, app_id }))
    }
}

/// In-memory map lookup for unit tests.
#[derive(Default)]
pub struct MemoryCustomDomainLookup {
    hosts: Mutex<HashMap<String, ResolvedDomain>>,
}

impl MemoryCustomDomainLookup {
    pub fn set(&self, host: &str, to: ResolvedDomain) {
        self.hosts
            .lock()
            .expect("custom domain lock")
            .insert(host.trim().trim_end_matches('.').to_ascii_lowercase(), to);
    }

    pub fn remove(&self, host: &str) {
        self.hosts
            .lock()
            .expect("custom domain lock")
            .remove(&host.trim().trim_end_matches('.').to_ascii_lowercase());
    }

    pub fn remove_app(&self, app: NodeId) {
        self.hosts
            .lock()
            .expect("custom domain lock")
            .retain(|_, r| r.app_id != app);
    }
}

#[async_trait]
impl CustomDomainLookup for MemoryCustomDomainLookup {
    async fn lookup(&self, host: &str) -> ruum_core::Result<Option<ResolvedDomain>> {
        Ok(self
            .hosts
            .lock()
            .expect("custom domain lock")
            .get(host)
            .copied())
    }
}

/// Short-lived bounded LRU cache in front of [`CustomDomainLookup`] (TTL <= 5 s; no journal feed
/// yet; backlog G1A-3: a full cache drops its oldest entries and is never emptied at once).
pub struct CustomDomainCache {
    inner: Arc<dyn CustomDomainLookup>,
    ttl: Duration,
    entries: LruTtlMap<String, Option<ResolvedDomain>>,
}

impl CustomDomainCache {
    pub fn new(inner: Arc<dyn CustomDomainLookup>) -> Self {
        Self::with_ttl(inner, HOST_TTL)
    }

    pub fn with_ttl(inner: Arc<dyn CustomDomainLookup>, ttl: Duration) -> Self {
        Self::with_ttl_and_max(inner, ttl, HOST_CACHE_MAX)
    }

    pub fn with_ttl_and_max(inner: Arc<dyn CustomDomainLookup>, ttl: Duration, max: usize) -> Self {
        Self {
            inner,
            ttl: ttl.min(Duration::from_secs(5)),
            entries: LruTtlMap::new(max),
        }
    }

    /// Returns a live cached custom-domain answer without hitting the database.
    pub fn get_cached(&self, host: &str) -> Option<Option<ResolvedDomain>> {
        self.entries.get(&host.to_string())
    }

    pub async fn lookup(&self, host: &str) -> ruum_core::Result<Option<ResolvedDomain>> {
        let key = host.to_string();
        if let Some(r) = self.entries.get(&key) {
            return Ok(r);
        }
        let asked = std::time::Instant::now();
        let epoch = self.entries.epoch();
        let r = self.inner.lookup(host).await?;
        self.entries.put_checked(key, r, self.ttl, asked, epoch);
        Ok(r)
    }

    /// Immediately forgets the cached entry for `host`.
    pub fn invalidate_host(&self, host: &str) {
        let key = host.trim().trim_end_matches('.').to_ascii_lowercase();
        self.entries.remove(&key);
    }

    /// Immediately forgets every cached custom domain pointing to `(tenant, app)`.
    pub fn invalidate_app(&self, tenant: TenantId, app: NodeId) {
        self.entries
            .retain(|_, r| !r.is_some_and(|r| r.tenant_id == tenant && r.app_id == app));
    }

    /// Immediately forgets every cached custom domain of `tenant` (and cached negative misses).
    pub fn invalidate_tenant(&self, tenant: TenantId) {
        self.entries
            .retain(|_, r| r.is_some_and(|r| r.tenant_id != tenant));
    }

    /// Immediately forgets every cached custom domain.
    pub fn invalidate_all(&self) {
        self.entries.clear();
    }

    /// Invalidates cached custom-domain entries for a journal event. Not wired to a journal feed
    /// yet (the gateway has none); in production the TTL bounds every change.
    pub fn invalidate_event(
        &self,
        event: EventType,
        tenant: TenantId,
        node_id: Option<NodeId>,
        data: &serde_json::Value,
    ) {
        match event {
            EventType::AppDomainAdded | EventType::AppDomainRemoved => {
                if let Some(host) = data.get("host").and_then(|v| v.as_str()) {
                    self.invalidate_host(host);
                } else if let Some(app) = node_id {
                    self.invalidate_app(tenant, app);
                }
            }
            EventType::AppDeployed
            | EventType::AppRolledBack
            | EventType::NodeTrashed
            | EventType::NodePurged => {
                if let Some(app) = node_id {
                    self.invalidate_app(tenant, app);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cache_keeps_answers_briefly_and_invalidates_on_domain_events() {
        let mem = Arc::new(MemoryCustomDomainLookup::default());
        let cache = CustomDomainCache::with_ttl(mem.clone(), Duration::from_millis(200));
        let r = ResolvedDomain {
            tenant_id: TenantId::new(),
            app_id: NodeId::new(),
        };
        assert_eq!(cache.lookup("plants.example.ee").await.unwrap(), None);
        mem.set("plants.example.ee", r);
        // Cached negative holds for TTL until invalidated.
        assert_eq!(cache.lookup("plants.example.ee").await.unwrap(), None);
        cache.invalidate_event(
            EventType::AppDomainAdded,
            r.tenant_id,
            Some(r.app_id),
            &serde_json::json!({ "domain_id": Uuid::now_v7(), "host": "plants.example.ee" }),
        );
        assert_eq!(cache.lookup("plants.example.ee").await.unwrap(), Some(r));
        mem.remove("plants.example.ee");
        // Cached positive holds until `app.domain_removed` arrives.
        assert_eq!(cache.lookup("plants.example.ee").await.unwrap(), Some(r));
        cache.invalidate_event(
            EventType::AppDomainRemoved,
            r.tenant_id,
            Some(r.app_id),
            &serde_json::json!({ "domain_id": Uuid::now_v7(), "host": "plants.example.ee" }),
        );
        assert_eq!(cache.lookup("plants.example.ee").await.unwrap(), None);
        // TTL cap is never above 5 s.
        let long = CustomDomainCache::with_ttl(mem, Duration::from_secs(60));
        assert!(long.ttl <= Duration::from_secs(5));
    }

    /// Backlog G1A-3: a full custom-domain cache drops old entries and is never emptied at once.
    #[tokio::test]
    async fn a_full_custom_domain_cache_drops_old_entries_and_never_clears_at_once() {
        let mem = Arc::new(MemoryCustomDomainLookup::default());
        let cache = CustomDomainCache::with_ttl_and_max(mem.clone(), Duration::from_secs(3), 4);
        let r = ResolvedDomain {
            tenant_id: TenantId::new(),
            app_id: NodeId::new(),
        };
        mem.set("hot.example.ee", r);
        assert_eq!(cache.lookup("hot.example.ee").await.unwrap(), Some(r));

        for i in 0..20 {
            assert_eq!(
                cache.lookup(&format!("cold{i}.example.ee")).await.unwrap(),
                None
            );
            assert_eq!(cache.get_cached("hot.example.ee"), Some(Some(r)));
        }
        assert_eq!(cache.entries.len(), 4);
    }

    /// Rule 4: a late custom-domain lookup started before invalidation must not repopulate cache.
    #[tokio::test]
    async fn late_domain_lookup_from_before_invalidation_is_not_stored() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::sync::Notify;

        struct GatedDomain {
            entered: Notify,
            release: Notify,
            value: Mutex<Option<ResolvedDomain>>,
            calls: AtomicUsize,
        }

        #[async_trait]
        impl CustomDomainLookup for GatedDomain {
            async fn lookup(&self, _host: &str) -> ruum_core::Result<Option<ResolvedDomain>> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                let v = *self.value.lock().unwrap();
                if n == 0 {
                    self.entered.notify_one();
                    self.release.notified().await;
                }
                Ok(v)
            }
        }

        let r = ResolvedDomain {
            tenant_id: TenantId::new(),
            app_id: NodeId::new(),
        };
        let lookup = Arc::new(GatedDomain {
            entered: Notify::new(),
            release: Notify::new(),
            value: Mutex::new(Some(r)),
            calls: AtomicUsize::new(0),
        });
        let cache = Arc::new(CustomDomainCache::new(lookup.clone()));

        let cache_bg = cache.clone();
        let inflight =
            tokio::spawn(async move { cache_bg.lookup("plants.example.ee").await.unwrap() });
        lookup.entered.notified().await;

        *lookup.value.lock().unwrap() = None;
        cache.invalidate_host("plants.example.ee");

        lookup.release.notify_one();
        assert_eq!(inflight.await.unwrap(), Some(r));
        assert_eq!(cache.get_cached("plants.example.ee"), None);
        assert_eq!(cache.lookup("plants.example.ee").await.unwrap(), None);
        assert_eq!(lookup.calls.load(Ordering::SeqCst), 2);
    }
}
