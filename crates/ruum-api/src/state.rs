//! The shared state of all handlers.

use crate::signup::EmailAllowList;
use ruum_core::Services;
use ruum_core::databases::query::{PublicQueryCache, PublicQueryConfig};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Settings that the API needs at run time.
#[derive(Clone, Debug)]
pub struct ApiConfig {
    /// The public base URL, for example `https://ruum.localhost`.
    pub public_url: String,
    /// The base URL for share links and downloads on the user content domain.
    pub content_url: String,
    /// The URL of the WebDAV host (decision 0002-3), for example `https://dav.ruum.localhost/`.
    /// `createAppPassword` returns it as `dav_url`.
    pub dav_url: String,
    /// The email allow-list for sign-up and tenant creation ([`crate::signup`]). `None`: open.
    pub signup: Option<Arc<EmailAllowList>>,
    /// The platform admins of the admin console (`RUUM_PLATFORM_ADMINS`, card ADMIN-1). Empty:
    /// the console refuses everyone.
    pub platform_admins: Arc<ruum_core::admin::PlatformAdmins>,
    /// Limits and cache TTL for `queryPublicDatabase` (card V-1b).
    pub public_query: PublicQueryConfig,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            public_url: "https://ruum.localhost".into(),
            content_url: "https://content.ruumapps.localhost".into(),
            dav_url: "https://dav.ruum.localhost/".into(),
            signup: None,
            platform_admins: Arc::default(),
            public_query: PublicQueryConfig::default(),
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub services: Services,
    pub config: ApiConfig,
    /// The (session, tenant) pairs whose first use is known to be recorded, or that need no
    /// record (the home tenant) (decision 0003-4).
    pub(crate) sessions_seen: Arc<SessionsSeen>,
    /// Short bounded response cache for `queryPublicDatabase` (card V-1b).
    pub(crate) public_query_cache: Arc<PublicQueryCache>,
    /// Bounds concurrent long-poll waiters on `GET /internal/gateway/v1/invalidations` (card
    /// GW-FEED: at most one waiting request per gateway replica is expected).
    pub(crate) gateway_invalidation_waiters: Arc<tokio::sync::Semaphore>,
}

impl AppState {
    pub fn new(services: Services, config: ApiConfig) -> Self {
        Self {
            services,
            config,
            sessions_seen: Arc::default(),
            public_query_cache: Arc::new(PublicQueryCache::new()),
            gateway_invalidation_waiters: Arc::new(tokio::sync::Semaphore::new(
                crate::internal::gateway::MAX_INVALIDATION_WAITERS,
            )),
        }
    }

    /// Tests: overrides the concurrent waiter limit of `GET /internal/gateway/v1/invalidations`.
    pub fn with_invalidation_waiter_limit(mut self, max: usize) -> Self {
        self.gateway_invalidation_waiters = Arc::new(tokio::sync::Semaphore::new(max));
        self
    }

    /// All in-memory services and the default config, for tests.
    pub fn in_memory() -> Self {
        Self::new(Services::in_memory(), ApiConfig::default())
    }
}

/// A small in-process cache of the web sessions whose first use in a tenant is recorded
/// (`session_tenants`, decision 0003-4), so later requests skip the lookups and the insert. The
/// table, not this cache, is the source of truth: a second process or a restart writes nothing
/// twice, because the insert of the marker does nothing when the row exists.
#[derive(Default)]
pub struct SessionsSeen {
    pairs: Mutex<HashSet<(Uuid, ruum_core::TenantId)>>,
}

/// When the cache holds this many pairs, it starts again empty.
const SESSIONS_SEEN_MAX: usize = 100_000;

impl SessionsSeen {
    pub(crate) fn contains(&self, session: Uuid, tenant: ruum_core::TenantId) -> bool {
        self.pairs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&(session, tenant))
    }

    pub(crate) fn insert(&self, session: Uuid, tenant: ruum_core::TenantId) {
        let mut p = self.pairs.lock().unwrap_or_else(|e| e.into_inner());
        if p.len() >= SESSIONS_SEEN_MAX {
            p.clear();
        }
        p.insert((session, tenant));
    }
}
