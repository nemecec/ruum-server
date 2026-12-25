//! Long-poll cache invalidation follower and metrics for `ruum-gateway` (card GW-FEED; backlog
//! T-549, T-190, PR1-4, T-209, G1A-1; `panel/design-t190.md` Option A).
//!
//! Each gateway replica runs one background task ([`spawn_invalidation_follower`]) that long-polls
//! `GET /internal/gateway/v1/invalidations` on `ruum-server`'s internal listener with the
//! gateway's bearer token (`RUUM_GATEWAY_TELEMETRY_TOKEN_FILE`):
//!
//! - **Rule 1 (TTLs stay)**: `CHECK_TTL` and `HOST_TTL` remain the fail-safe ceiling. A slow,
//!   broken or missing feed never blocks request handling and never extends a cache entry's life.
//! - **Rule 5 (Rolling release)**: `404` / `405` from an older server causes the follower to go on
//!   without the feed (relying on existing TTLs) and probe again rarely
//!   ([`FollowerConfig::not_supported_retry`]). On a rollback or later upgrade, the follower
//!   recovers automatically and clears caches once (`resync`) when reconnecting after a gap.
//! - **Rule 6 (Security & bounds)**: sends the gateway bearer token only to the internal listener,
//!   never logs the token, and maintains at most one waiting request per gateway replica.
//! - **Metrics**: [`InvalidationMetrics`] tracks the age since the last successful feed answer
//!   ([`InvalidationMetrics::last_answer_age`]) and the count of full-cache resyncs
//!   ([`InvalidationMetrics::resyncs`]).

use crate::Gateway;
use async_trait::async_trait;
use ruum_core::gateway_invalidations::{FeedPage, GatewayInvalidationStore, MAX_WAIT_SECS};
use ruum_core::identity::app_sign_in::wire::PREFIX;
use ruum_core::runtime::SecretValue;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Errors from polling the core's internal invalidation feed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeedError {
    /// `404` or `405`: an older server that does not serve the invalidation feed (Rule 5).
    NotSupported,
    /// `401`, `403`, or no gateway bearer credential configured on this gateway.
    Unauthorized,
    /// Network, timeout, `5xx`, `429`, or malformed JSON response.
    Transient(String),
}

impl std::fmt::Display for FeedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotSupported => write!(f, "invalidation feed not supported (404/405)"),
            Self::Unauthorized => write!(f, "invalidation feed refused gateway credential"),
            Self::Transient(msg) => write!(f, "invalidation feed error: {msg}"),
        }
    }
}

/// Module border for polling the core's invalidation feed (`HttpInvalidationFeed` in production;
/// `StoreInvalidationFeed` or fakes in tests).
#[async_trait]
pub trait InvalidationFeed: Send + Sync {
    async fn latest(&self) -> Result<FeedPage, FeedError>;
    async fn poll(&self, after: &str, wait: Duration) -> Result<FeedPage, FeedError>;
}

/// HTTP client for `GET /internal/gateway/v1/invalidations` on `ruum-server`'s internal listener.
pub struct HttpInvalidationFeed {
    base: String,
    token: Option<SecretValue>,
    client: reqwest::Client,
}

impl HttpInvalidationFeed {
    /// Builds a client for the core's internal listener at `base` (`RUUM_GATEWAY_INTERNAL_URL`).
    /// Never uses environment proxies and never follows redirects.
    pub fn new(base: &str, token: Option<SecretValue>) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|e| format!("invalidation feed client: {e}"))?;
        Ok(Self {
            base: base.trim_end_matches('/').to_owned(),
            token,
            client,
        })
    }

    async fn get_page(
        &self,
        query: &[(&str, String)],
        timeout: Duration,
    ) -> Result<FeedPage, FeedError> {
        let Some(token) = &self.token else {
            return Err(FeedError::Unauthorized);
        };
        let url = format!("{}{PREFIX}/invalidations", self.base);
        let resp = self
            .client
            .get(&url)
            .timeout(timeout)
            .bearer_auth(token.expose())
            .query(query)
            .send()
            .await
            .map_err(|e| FeedError::Transient(e.without_url().to_string()))?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND
            || status == reqwest::StatusCode::METHOD_NOT_ALLOWED
        {
            return Err(FeedError::NotSupported);
        }
        if status == reqwest::StatusCode::UNAUTHORIZED
            || status == reqwest::StatusCode::FORBIDDEN
        {
            return Err(FeedError::Unauthorized);
        }
        if !status.is_success() {
            return Err(FeedError::Transient(format!("status {status}")));
        }
        resp.json::<FeedPage>()
            .await
            .map_err(|e| FeedError::Transient(e.without_url().to_string()))
    }
}

#[async_trait]
impl InvalidationFeed for HttpInvalidationFeed {
    async fn latest(&self) -> Result<FeedPage, FeedError> {
        self.get_page(
            &[("after", "latest".to_owned())],
            Duration::from_secs(10),
        )
        .await
    }

    async fn poll(&self, after: &str, wait: Duration) -> Result<FeedPage, FeedError> {
        let wait_secs = wait.as_secs().min(MAX_WAIT_SECS);
        let timeout = Duration::from_secs(wait_secs + 10);
        self.get_page(
            &[
                ("after", after.to_owned()),
                ("wait", wait_secs.to_string()),
            ],
            timeout,
        )
        .await
    }
}

/// Direct-store adapter for integration tests without an HTTP hop.
pub struct StoreInvalidationFeed {
    store: Arc<dyn GatewayInvalidationStore>,
}

impl StoreInvalidationFeed {
    pub fn new(store: Arc<dyn GatewayInvalidationStore>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl InvalidationFeed for StoreInvalidationFeed {
    async fn latest(&self) -> Result<FeedPage, FeedError> {
        let cursor = self
            .store
            .latest_cursor()
            .await
            .map_err(|e| FeedError::Transient(e.to_string()))?;
        Ok(FeedPage {
            cursor,
            resync: false,
            has_more: false,
            items: Vec::new(),
        })
    }

    async fn poll(&self, after: &str, wait: Duration) -> Result<FeedPage, FeedError> {
        let mut rx = self.store.subscribe();
        let page = self
            .store
            .read_after(after, ruum_core::gateway_invalidations::DEFAULT_LIMIT)
            .await
            .map_err(|e| FeedError::Transient(e.to_string()))?;
        if !page.items.is_empty() || page.resync || wait.is_zero() {
            return Ok(page);
        }
        let _ = tokio::time::timeout(wait, rx.recv()).await;
        self.store
            .read_after(after, ruum_core::gateway_invalidations::DEFAULT_LIMIT)
            .await
            .map_err(|e| FeedError::Transient(e.to_string()))
    }
}

/// Metrics of the gateway's invalidation feed (card GW-FEED):
/// - age of the last successful answer from the feed ([`Self::last_answer_age`])
/// - count of full-cache resyncs ([`Self::resyncs`])
pub struct InvalidationMetrics {
    started: Instant,
    /// `0` = no answer received yet; otherwise `elapsed_ms_since_started + 1`.
    last_answer_ms: AtomicU64,
    pub resyncs: AtomicU64,
    pub applied: AtomicU64,
    pub errors: AtomicU64,
}

/// Point-in-time snapshot of [`InvalidationMetrics`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidationMetricsSnapshot {
    /// Age since the last successful feed answer, or `None` if no answer has arrived yet.
    pub last_answer_age: Option<Duration>,
    /// Total number of full-cache resyncs executed by this gateway replica.
    pub resyncs: u64,
    /// Total number of invalidation items applied.
    pub applied: u64,
    /// Total number of transient feed errors.
    pub errors: u64,
}

impl Default for InvalidationMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl InvalidationMetrics {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            last_answer_ms: AtomicU64::new(0),
            resyncs: AtomicU64::new(0),
            applied: AtomicU64::new(0),
            errors: AtomicU64::new(0),
        }
    }

    pub fn record_answer(&self) {
        self.record_answer_at(Instant::now());
    }

    pub fn record_answer_at(&self, now: Instant) {
        let ms = u64::try_from(now.saturating_duration_since(self.started).as_millis())
            .unwrap_or(u64::MAX - 1)
            .saturating_add(1);
        self.last_answer_ms.store(ms, Ordering::Relaxed);
    }

    pub fn record_resync(&self) {
        self.resyncs.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_applied(&self, count: u64) {
        self.applied.fetch_add(count, Ordering::Relaxed);
    }

    pub fn record_error(&self) {
        self.errors.fetch_add(1, Ordering::Relaxed);
    }

    /// Age since the last successful feed answer (`None` before the first answer).
    pub fn last_answer_age(&self) -> Option<Duration> {
        self.last_answer_age_at(Instant::now())
    }

    pub fn last_answer_age_at(&self, now: Instant) -> Option<Duration> {
        let recorded = self.last_answer_ms.load(Ordering::Relaxed);
        if recorded == 0 {
            return None;
        }
        let now_ms = u64::try_from(now.saturating_duration_since(self.started).as_millis())
            .unwrap_or(u64::MAX);
        Some(Duration::from_millis(now_ms.saturating_sub(recorded - 1)))
    }

    pub fn resync_count(&self) -> u64 {
        self.resyncs.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> InvalidationMetricsSnapshot {
        self.snapshot_at(Instant::now())
    }

    pub fn snapshot_at(&self, now: Instant) -> InvalidationMetricsSnapshot {
        InvalidationMetricsSnapshot {
            last_answer_age: self.last_answer_age_at(now),
            resyncs: self.resyncs.load(Ordering::Relaxed),
            applied: self.applied.load(Ordering::Relaxed),
            errors: self.errors.load(Ordering::Relaxed),
        }
    }
}

/// Settings of the background invalidation follower.
#[derive(Clone, Copy, Debug)]
pub struct FollowerConfig {
    /// Long-poll wait passed to the server (capped at `MAX_WAIT_SECS` = 25 s).
    pub wait: Duration,
    /// Initial backoff after a transient error.
    pub backoff_min: Duration,
    /// Maximum backoff after repeated transient errors.
    pub backoff_max: Duration,
    /// How long to wait before re-probing when an older server returns `404`/`405` (Rule 5).
    pub not_supported_retry: Duration,
    /// How long to wait before re-probing when the credential is missing or refused.
    pub unauthorized_retry: Duration,
}

impl Default for FollowerConfig {
    fn default() -> Self {
        Self {
            wait: Duration::from_secs(MAX_WAIT_SECS),
            backoff_min: Duration::from_millis(200),
            backoff_max: Duration::from_secs(2),
            not_supported_retry: Duration::from_secs(60),
            unauthorized_retry: Duration::from_secs(60),
        }
    }
}

/// Result of one [`FollowerState::step`] iteration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepOutcome {
    /// Succeeded (applied items, resynced, or timed out cleanly): loop immediately.
    Continue,
    /// Failed or unsupported: sleep for the returned duration before the next step.
    Sleep(Duration),
}

/// Mutable state of one gateway replica's invalidation follower.
pub struct FollowerState {
    cursor: Option<String>,
    had_gap: bool,
    backoff: Duration,
    last_warn: Option<Instant>,
}

impl FollowerState {
    pub fn new(cfg: &FollowerConfig) -> Self {
        Self {
            cursor: None,
            had_gap: false,
            backoff: cfg.backoff_min,
            last_warn: None,
        }
    }

    pub fn cursor(&self) -> Option<&str> {
        self.cursor.as_deref()
    }

    fn should_warn(&mut self) -> bool {
        let now = Instant::now();
        if self
            .last_warn
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(30))
        {
            self.last_warn = Some(now);
            true
        } else {
            false
        }
    }

    /// Runs one poll iteration and applies any invalidations or resync to `gw`.
    pub async fn step(
        &mut self,
        gw: &Gateway,
        feed: &dyn InvalidationFeed,
        cfg: &FollowerConfig,
    ) -> StepOutcome {
        let result = match &self.cursor {
            None => feed.latest().await,
            Some(cur) => feed.poll(cur, cfg.wait).await,
        };
        match result {
            Ok(page) => {
                gw.invalidation_metrics.record_answer();
                self.backoff = cfg.backoff_min;
                let was_init = self.cursor.is_none();
                if page.resync || (was_init && self.had_gap) {
                    gw.invalidate_all_caches();
                    gw.invalidation_metrics.record_resync();
                    tracing::info!(
                        target: "ruum::gateway",
                        resyncs = gw.invalidation_metrics.resync_count(),
                        "gateway invalidation feed resynced; all caches cleared"
                    );
                } else if !page.items.is_empty() {
                    for item in &page.items {
                        gw.apply_invalidation(item);
                    }
                    gw.invalidation_metrics
                        .record_applied(page.items.len() as u64);
                }
                self.had_gap = false;
                self.cursor = Some(page.cursor);
                StepOutcome::Continue
            }
            Err(FeedError::NotSupported) => {
                // Rule 5: old server (404/405) or rollback — keep serving with existing TTLs and
                // re-probe rarely.
                self.cursor = None;
                self.had_gap = true;
                self.backoff = cfg.backoff_min;
                if self.should_warn() {
                    tracing::info!(
                        target: "ruum::gateway",
                        retry_secs = cfg.not_supported_retry.as_secs(),
                        "core does not serve the invalidation feed (404); relying on cache TTLs"
                    );
                }
                StepOutcome::Sleep(cfg.not_supported_retry)
            }
            Err(FeedError::Unauthorized) => {
                self.had_gap = true;
                self.backoff = cfg.backoff_min;
                if self.should_warn() {
                    tracing::warn!(
                        target: "ruum::gateway",
                        retry_secs = cfg.unauthorized_retry.as_secs(),
                        "invalidation feed credential missing or refused; relying on cache TTLs"
                    );
                }
                StepOutcome::Sleep(cfg.unauthorized_retry)
            }
            Err(FeedError::Transient(err)) => {
                gw.invalidation_metrics.record_error();
                let wait = self.backoff;
                self.backoff = (self.backoff * 2).min(cfg.backoff_max);
                if self.should_warn() {
                    let age_ms = gw
                        .invalidation_metrics
                        .last_answer_age()
                        .map(|d| d.as_millis() as u64);
                    tracing::warn!(
                        target: "ruum::gateway",
                        error = %err,
                        feed_last_answer_age_ms = ?age_ms,
                        feed_resyncs = gw.invalidation_metrics.resync_count(),
                        "gateway invalidation feed poll failed; retrying with backoff"
                    );
                }
                StepOutcome::Sleep(wait)
            }
        }
    }
}

/// Spawns the single per-replica background task that follows `feed` and applies invalidations
/// to `gw`. Never blocks request handling.
pub fn spawn_invalidation_follower(
    gw: Arc<Gateway>,
    feed: Arc<dyn InvalidationFeed>,
    cfg: FollowerConfig,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut state = FollowerState::new(&cfg);
        loop {
            if let StepOutcome::Sleep(delay) = state.step(&gw, feed.as_ref(), &cfg).await {
                tokio::time::sleep(delay).await;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Config;
    use crate::core_api::{CoreApi, CoreResult};
    use crate::domains::{MemoryCustomDomainLookup, ResolvedDomain};
    use crate::host::{MemoryHostLookup, Resolved, parse};
    use crate::partner::{MemoryPartnerKeyLookup, ResolvedPartnerKey};
    use crate::static_files::NoSiteFiles;
    use crate::token::UserTokenSigner;
    use ruum_core::gateway_invalidations::{InvalidationItem, NewInvalidation};
    use ruum_core::gateway_invalidations::memory::MemoryGatewayInvalidations;
    use ruum_core::identity::app_sign_in::wire::{
        AgentAnswer, AgentRequest, DeploymentInfo, DeploymentQuery, EndSessionRequest,
        PartnerKeyInfo, PartnerKeyQuery, RedeemRequest, RedeemResponse, SessionInfo,
        SessionRequest,
    };
    use ruum_core::identity::app_sign_in::{AppBinding, AppEnv};
    use ruum_core::{NodeId, TenantId};
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use uuid::Uuid;

    #[derive(Default)]
    struct DummyCore;

    #[async_trait]
    impl CoreApi for DummyCore {
        async fn deployment(&self, _: &DeploymentQuery) -> CoreResult<Option<DeploymentInfo>> {
            Ok(Some(DeploymentInfo {
                environment: AppEnv::Live,
                access: "platform".into(),
                public_approved: false,
                public_role: None,
                serving: true,
                sandbox: false,
                telemetry_mode: "privacy".into(),
                report_widget_enabled: false,
                report_widget_position: "bottom_right".into(),
            }))
        }
        async fn redeem(&self, _: &RedeemRequest) -> CoreResult<Option<RedeemResponse>> {
            Ok(None)
        }
        async fn session(&self, _: &SessionRequest) -> CoreResult<Option<SessionInfo>> {
            Ok(Some(SessionInfo {
                sub: "pairwise:x".into(),
                allowed: true,
                roles: vec!["editor".into()],
                admitted: true,
            }))
        }
        async fn end_session(&self, _: &EndSessionRequest) -> CoreResult<()> {
            Ok(())
        }
        async fn agent(&self, _: &AgentRequest) -> CoreResult<AgentAnswer> {
            Ok(AgentAnswer::Foreign)
        }
        async fn partner_key(&self, _: &PartnerKeyQuery) -> CoreResult<Option<PartnerKeyInfo>> {
            Ok(None)
        }
    }

    fn test_gateway() -> (
        Gateway,
        Arc<MemoryHostLookup>,
        Arc<MemoryCustomDomainLookup>,
        Arc<MemoryPartnerKeyLookup>,
    ) {
        let hosts = Arc::new(MemoryHostLookup::default());
        let domains = Arc::new(MemoryCustomDomainLookup::default());
        let partners = Arc::new(MemoryPartnerKeyLookup::default());
        let gw = Gateway::new(
            Config {
                apps_domain: "ruumapps.localhost".into(),
                platform_url: "https://ruum.localhost".into(),
                ui_origin: "https://ruum.localhost".into(),
            },
            hosts.clone(),
            Arc::new(DummyCore),
            UserTokenSigner::from_seed("https://ruum.localhost", [1u8; 32]),
            Arc::new(NoSiteFiles),
        )
        .with_custom_domains(domains.clone())
        .with_partner_keys(partners.clone());
        (gw, hosts, domains, partners)
    }

    struct ScriptedFeed {
        answers: Mutex<VecDeque<Result<FeedPage, FeedError>>>,
    }

    impl ScriptedFeed {
        fn new(answers: Vec<Result<FeedPage, FeedError>>) -> Self {
            Self {
                answers: Mutex::new(answers.into()),
            }
        }
    }

    #[async_trait]
    impl InvalidationFeed for ScriptedFeed {
        async fn latest(&self) -> Result<FeedPage, FeedError> {
            self.answers
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Err(FeedError::Transient("empty".into())))
        }

        async fn poll(&self, _after: &str, _wait: Duration) -> Result<FeedPage, FeedError> {
            self.answers
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Err(FeedError::Transient("empty".into())))
        }
    }

    /// Rule 5 (rolling release & rollback) + Metrics (last_answer_age & resyncs).
    #[tokio::test]
    async fn rolling_release_404_fallback_recovery_rollback_and_metrics() {
        let (gw, hosts, domains, partners) = test_gateway();
        let tenant = TenantId::new();
        let app = NodeId::new();
        let dep = Uuid::now_v7();
        let key_id = Uuid::now_v7();
        let key_hash = [5u8; 32];
        let host = parse("garden.acme.ruumapps.localhost", "ruumapps.localhost").unwrap();

        hosts.set(
            host.clone(),
            Resolved {
                tenant_id: tenant,
                app_id: app,
                deployment_id: dep,
            },
        );
        domains.set(
            "plants.example.ee",
            ResolvedDomain {
                tenant_id: tenant,
                app_id: app,
            },
        );
        partners.insert(
            key_hash,
            ResolvedPartnerKey {
                tenant_id: tenant,
                key_id,
            },
        );

        // Populate caches.
        assert!(gw.hosts.lookup(&host).await.unwrap().is_some());
        assert!(gw.domains.lookup("plants.example.ee").await.unwrap().is_some());
        assert!(gw.partner_keys.lookup(key_hash).await.unwrap().is_some());
        assert_eq!(gw.invalidation_metrics.last_answer_age(), None);
        assert_eq!(gw.invalidation_metrics.resync_count(), 0);

        let cfg = FollowerConfig {
            wait: Duration::from_secs(1),
            backoff_min: Duration::from_millis(10),
            backoff_max: Duration::from_millis(50),
            not_supported_retry: Duration::from_secs(60),
            unauthorized_retry: Duration::from_secs(60),
        };
        let feed = ScriptedFeed::new(vec![
            // 1. Old server answers 404: go on without feed, retry rarely (60 s).
            Err(FeedError::NotSupported),
            // 2. Server upgrades and answers `latest`: triggers resync because we had a gap!
            Ok(FeedPage {
                cursor: "c1".into(),
                resync: false,
                has_more: false,
                items: vec![],
            }),
            // 3. Server sends an explicit resync: true.
            Ok(FeedPage {
                cursor: "c2".into(),
                resync: true,
                has_more: false,
                items: vec![],
            }),
            // 4. Server rolls back to older release (404 again): drops cursor, retries rarely.
            Err(FeedError::NotSupported),
        ]);
        let mut state = FollowerState::new(&cfg);

        // Step 1: 404 -> sleeps 60 s, caches untouched (TTLs stay).
        assert_eq!(
            state.step(&gw, &feed, &cfg).await,
            StepOutcome::Sleep(Duration::from_secs(60))
        );
        assert!(state.cursor().is_none());
        assert!(gw.hosts.get_cached(&host).is_some());
        assert_eq!(gw.invalidation_metrics.last_answer_age(), None);

        // Step 2: Upgraded server responds -> clears all caches once & records answer + resync.
        assert_eq!(state.step(&gw, &feed, &cfg).await, StepOutcome::Continue);
        assert_eq!(state.cursor(), Some("c1"));
        assert!(gw.hosts.get_cached(&host).is_none());
        assert!(gw.domains.get_cached("plants.example.ee").is_none());
        assert!(gw.partner_keys.get_cached(key_hash).is_none());
        assert!(gw.invalidation_metrics.last_answer_age().is_some());
        assert_eq!(gw.invalidation_metrics.resync_count(), 1);

        // Step 3: Explicit resync -> clears caches again & increments resync count.
        assert!(gw.hosts.lookup(&host).await.unwrap().is_some());
        assert_eq!(state.step(&gw, &feed, &cfg).await, StepOutcome::Continue);
        assert_eq!(state.cursor(), Some("c2"));
        assert!(gw.hosts.get_cached(&host).is_none());
        assert_eq!(gw.invalidation_metrics.resync_count(), 2);

        // Step 4: Rollback to old server (404) -> drops cursor & backs off to 60 s.
        assert_eq!(
            state.step(&gw, &feed, &cfg).await,
            StepOutcome::Sleep(Duration::from_secs(60))
        );
        assert!(state.cursor().is_none());
    }

    /// End-to-end follower against `MemoryGatewayInvalidations` applying all invalidation kinds
    /// and unknown future kinds cleanly.
    #[tokio::test]
    async fn follower_applies_invalidations_from_store_and_handles_unknown_kind() {
        let (gw, hosts, domains, partners) = test_gateway();
        let store = Arc::new(MemoryGatewayInvalidations::new());
        let feed = StoreInvalidationFeed::new(store.clone());
        let cfg = FollowerConfig {
            wait: Duration::ZERO,
            ..FollowerConfig::default()
        };
        let mut state = FollowerState::new(&cfg);

        // Initial `latest` cursor.
        assert_eq!(state.step(&gw, &feed, &cfg).await, StepOutcome::Continue);

        let tenant = TenantId::new();
        let app = NodeId::new();
        let dep = Uuid::now_v7();
        let key_id = Uuid::now_v7();
        let key_hash = [9u8; 32];
        let binding = AppBinding::live(tenant, app);
        let host = parse("shop.acme.ruumapps.localhost", "ruumapps.localhost").unwrap();

        hosts.set(
            host.clone(),
            Resolved {
                tenant_id: tenant,
                app_id: app,
                deployment_id: dep,
            },
        );
        domains.set(
            "shop.example.ee",
            ResolvedDomain {
                tenant_id: tenant,
                app_id: app,
            },
        );
        partners.insert(
            key_hash,
            ResolvedPartnerKey {
                tenant_id: tenant,
                key_id,
            },
        );

        gw.hosts.lookup(&host).await.unwrap();
        gw.domains.lookup("shop.example.ee").await.unwrap();
        gw.partner_keys.lookup(key_hash).await.unwrap();
        gw.core.session(&binding, "sess-1").await.unwrap();
        assert!(gw.core.cached_session(&binding, "sess-1").is_some());

        // 1. Partner key revoked drops partner key only.
        store.record(NewInvalidation::partner_key_revoked(
            tenant,
            Some(app),
            key_id,
        ));
        assert_eq!(state.step(&gw, &feed, &cfg).await, StepOutcome::Continue);
        assert!(gw.partner_keys.get_cached(key_hash).is_none());
        assert!(gw.core.cached_session(&binding, "sess-1").is_some());

        // 2. App role change drops app session only.
        store.record(NewInvalidation::app_roles_changed(tenant, app));
        assert_eq!(state.step(&gw, &feed, &cfg).await, StepOutcome::Continue);
        assert!(gw.core.cached_session(&binding, "sess-1").is_none());
        assert!(gw.hosts.get_cached(&host).is_some());

        // 3. Domain changed drops custom domain + activate miss.
        gw.core.activate_domain("shop.example.ee").await.unwrap();
        assert!(gw.core.is_activate_miss_cached("shop.example.ee"));
        store.record(NewInvalidation::domain_changed(
            tenant,
            Some(app),
            Some("shop.example.ee"),
        ));
        assert_eq!(state.step(&gw, &feed, &cfg).await, StepOutcome::Continue);
        assert!(gw.domains.get_cached("shop.example.ee").is_none());
        assert!(!gw.core.is_activate_miss_cached("shop.example.ee"));

        // 4. Unknown future kind from a newer server conservatively clears the tenant's caches.
        let unknown = InvalidationItem {
            seq: 99,
            kind: "future_kind_v2".into(),
            tenant_id: tenant,
            app_id: None,
            target_id: None,
            host: None,
        };
        gw.apply_invalidation(&unknown);
        assert!(gw.hosts.get_cached(&host).is_none());
    }
}
