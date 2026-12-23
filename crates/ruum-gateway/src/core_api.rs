//! The small internal API of the core that the gateway asks (decision 0006-1; the routes are in
//! `ruum-api`'s internal listener, the types in `ruum_core::identity::app_sign_in::wire`).
//!
//! [`CoreApi`] is the module border: [`HttpCore`] talks to the core's internal listener
//! (`RUUM_GATEWAY_INTERNAL_URL`), tests use any other implementation. [`CoreCache`] keeps the
//! answers that the access check needs for at most [`CHECK_TTL`] per visitor and app, so a
//! removed right or role, a sign-out of Ruum and a withdrawn public approval stop working within
//! 5 seconds (card G-1a). Errors fail closed: the request gets the gateway's `503` page.

use async_trait::async_trait;
use ruum_core::identity::app_sign_in::AppBinding;
use ruum_core::identity::app_sign_in::wire::{
    ActivateDomainAnswer, ActivateDomainQuery, AgentAnswer, AgentRequest, AppBindingAnswer,
    AppBindingQuery, DeploymentInfo, DeploymentQuery, EndSessionRequest, GatewayActivityReport,
    GatewayMetricsReport, LiveDeploymentInfo, LiveDeploymentQuery, PREFIX, PartnerKeyInfo,
    PartnerKeyQuery, RedeemRequest, RedeemResponse, SessionInfo, SessionRequest,
};
use ruum_core::runtime::SecretValue;
use ruum_core::{NodeId, TenantId};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long the gateway keeps an answer of the access check (at most 5 s, card G-1a).
pub const CHECK_TTL: Duration = Duration::from_secs(3);
/// How long it keeps a refusal (a cookie or token that the core does not know).
pub const REFUSAL_TTL: Duration = Duration::from_secs(1);
/// How long a report of activity may take (card LR-2): less than the time between two reports.
const ACTIVITY_TIMEOUT: Duration =
    Duration::from_secs(ruum_core::identity::app_sign_in::wire::ACTIVITY_TIMEOUT_SECS);
/// The most cached answers of each kind.
pub const CACHE_MAX: usize = 50_000;

/// An error of the core API (the request fails closed).
#[derive(Debug)]
pub struct CoreError(pub String);

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the core API failed: {}", self.0)
    }
}

pub type CoreResult<T> = Result<T, CoreError>;

/// The questions the gateway asks the core.
#[async_trait]
pub trait CoreApi: Send + Sync {
    async fn deployment(&self, q: &DeploymentQuery) -> CoreResult<Option<DeploymentInfo>>;
    async fn redeem(&self, r: &RedeemRequest) -> CoreResult<Option<RedeemResponse>>;
    async fn session(&self, r: &SessionRequest) -> CoreResult<Option<SessionInfo>>;
    async fn end_session(&self, r: &EndSessionRequest) -> CoreResult<()>;
    async fn agent(&self, r: &AgentRequest) -> CoreResult<AgentAnswer>;
    async fn partner_key(&self, q: &PartnerKeyQuery) -> CoreResult<Option<PartnerKeyInfo>>;

    /// Verifies a short-lived `app_binding` token against the resolved `(tenant_id, app_id)`
    /// (card B-3b).
    async fn app_binding(&self, q: &AppBindingQuery) -> CoreResult<AppBindingAnswer> {
        let _ = q;
        Ok(AppBindingAnswer::Unauthorized)
    }

    /// The live serving deployment and tenant slug of an app resolved from a custom domain
    /// (card W-5).
    async fn live_deployment(
        &self,
        q: &LiveDeploymentQuery,
    ) -> CoreResult<Option<LiveDeploymentInfo>> {
        let _ = q;
        Ok(None)
    }

    /// Activates a `pending_certificate` custom domain on its first HTTPS request (card W-5).
    async fn activate_domain(
        &self,
        q: &ActivateDomainQuery,
    ) -> CoreResult<Option<ActivateDomainAnswer>> {
        let _ = q;
        Ok(None)
    }

    /// Sends per-deployment server-side HTTP counts from the gateway to the core (card W-3c).
    async fn report_metrics(&self, report: &GatewayMetricsReport) -> CoreResult<MetricsAnswer> {
        let _ = report;
        Ok(MetricsAnswer::Stored)
    }

    /// Reports the deployments whose open connections moved data (card LR-2). False when the core
    /// could not look at every item (`503`): send them again.
    async fn report_activity(&self, report: &GatewayActivityReport) -> CoreResult<bool> {
        let _ = report;
        Ok(true)
    }
}

/// The core's answer to a metrics report (card W-3c).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetricsAnswer {
    /// Stored (or skipped as invalid): the gateway drops what it sent.
    Stored,
    /// Refused for good (an older core, or a report it can never store): dropped too.
    Refused,
    /// The report was larger than the core takes (`413`): the gateway sends its samples again
    /// in smaller reports, and drops only a single sample the core refuses (Kimi round 7,
    /// finding 1).
    TooLarge,
}

/// The core's internal listener over HTTP.
pub struct HttpCore {
    base: String,
    /// The gateway's credential for its reports ([`Self::with_token`]).
    token: Option<SecretValue>,
    client: reqwest::Client,
}

impl HttpCore {
    /// A client of the internal listener at `base` (`http://ruum-server:8081`).
    pub fn new(base: &str) -> CoreResult<Self> {
        // Never through a proxy of the environment (`HTTP_PROXY`, `ALL_PROXY`): the answers
        // carry session secrets (Kimi review of run 14, R-3 finding 1).
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|e| CoreError(e.to_string()))?;
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            token: None,
            client,
        })
    }

    /// The gateway's bearer credential (the one of browser telemetry,
    /// `RUUM_GATEWAY_TELEMETRY_TOKEN_FILE`). The core takes the counts of the gateway only with
    /// it, because usage, caps and the automatic rollback follow them (independent Kimi review
    /// of I-8, I8-01). Without it [`CoreApi::report_metrics`] and [`CoreApi::report_activity`]
    /// fail and send nothing.
    pub fn with_token(mut self, token: Option<SecretValue>) -> Self {
        self.token = token;
        self
    }

    async fn post<B: serde::Serialize + Sync>(
        &self,
        path: &str,
        body: &B,
    ) -> CoreResult<reqwest::Response> {
        self.client
            .post(format!("{}{PREFIX}{path}", self.base))
            .json(body)
            .send()
            .await
            .map_err(|e| CoreError(format!("{path}: {}", e.without_url())))
    }

    async fn json_or_none<T: serde::de::DeserializeOwned>(
        path: &str,
        r: reqwest::Response,
        none: reqwest::StatusCode,
    ) -> CoreResult<Option<T>> {
        let status = r.status();
        if status == none {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(CoreError(format!("{path}: status {status}")));
        }
        r.json::<T>()
            .await
            .map(Some)
            .map_err(|e| CoreError(format!("{path}: {}", e.without_url())))
    }
}

#[async_trait]
impl CoreApi for HttpCore {
    async fn deployment(&self, q: &DeploymentQuery) -> CoreResult<Option<DeploymentInfo>> {
        let r = self.post("/deployment", q).await?;
        Self::json_or_none("/deployment", r, reqwest::StatusCode::NOT_FOUND).await
    }

    async fn redeem(&self, q: &RedeemRequest) -> CoreResult<Option<RedeemResponse>> {
        let r = self.post("/redeem", q).await?;
        Self::json_or_none("/redeem", r, reqwest::StatusCode::BAD_REQUEST).await
    }

    async fn session(&self, q: &SessionRequest) -> CoreResult<Option<SessionInfo>> {
        let r = self.post("/session", q).await?;
        Self::json_or_none("/session", r, reqwest::StatusCode::NOT_FOUND).await
    }

    async fn end_session(&self, q: &EndSessionRequest) -> CoreResult<()> {
        let r = self.post("/session/end", q).await?;
        if r.status().is_success() {
            Ok(())
        } else {
            Err(CoreError(format!("/session/end: status {}", r.status())))
        }
    }

    async fn agent(&self, q: &AgentRequest) -> CoreResult<AgentAnswer> {
        let r = self.post("/agent", q).await?;
        Self::json_or_none("/agent", r, reqwest::StatusCode::NOT_FOUND)
            .await?
            .ok_or_else(|| CoreError("/agent: no answer".into()))
    }

    async fn partner_key(&self, q: &PartnerKeyQuery) -> CoreResult<Option<PartnerKeyInfo>> {
        let r = self.post("/partner-key", q).await?;
        Self::json_or_none("/partner-key", r, reqwest::StatusCode::NOT_FOUND).await
    }

    async fn app_binding(&self, q: &AppBindingQuery) -> CoreResult<AppBindingAnswer> {
        let r = self.post("/app-binding", q).await?;
        Self::json_or_none("/app-binding", r, reqwest::StatusCode::NOT_FOUND)
            .await?
            .ok_or_else(|| CoreError("/app-binding: no answer".into()))
    }

    async fn live_deployment(
        &self,
        q: &LiveDeploymentQuery,
    ) -> CoreResult<Option<LiveDeploymentInfo>> {
        let r = self.post("/live-deployment", q).await?;
        Self::json_or_none("/live-deployment", r, reqwest::StatusCode::NOT_FOUND).await
    }

    async fn activate_domain(
        &self,
        q: &ActivateDomainQuery,
    ) -> CoreResult<Option<ActivateDomainAnswer>> {
        let r = self.post("/domain/activate", q).await?;
        Self::json_or_none("/domain/activate", r, reqwest::StatusCode::NOT_FOUND).await
    }

    async fn report_metrics(&self, report: &GatewayMetricsReport) -> CoreResult<MetricsAnswer> {
        let Some(token) = &self.token else {
            return Err(CoreError("/metrics: no gateway credential".into()));
        };
        let r = self
            .client
            .post(format!("{}{PREFIX}/metrics", self.base))
            .bearer_auth(token.expose())
            .json(report)
            .send()
            .await
            .map_err(|e| CoreError(format!("/metrics: {}", e.without_url())))?;
        let status = r.status();
        if status.is_success() {
            Ok(MetricsAnswer::Stored)
        } else if status == reqwest::StatusCode::PAYLOAD_TOO_LARGE {
            Ok(MetricsAnswer::TooLarge)
        } else if matches!(
            status,
            reqwest::StatusCode::BAD_REQUEST
                | reqwest::StatusCode::NOT_FOUND
                | reqwest::StatusCode::METHOD_NOT_ALLOWED
        ) {
            // An older core without the endpoint, or a report it can never store.
            Ok(MetricsAnswer::Refused)
        } else {
            Err(CoreError(format!("/metrics: status {status}")))
        }
    }

    async fn report_activity(&self, report: &GatewayActivityReport) -> CoreResult<bool> {
        let Some(token) = &self.token else {
            return Err(CoreError("/activity: no gateway credential".into()));
        };
        let r = self
            .client
            .post(format!("{}{PREFIX}/activity", self.base))
            // The core asks its store and the runtime about each item.
            .timeout(ACTIVITY_TIMEOUT)
            .bearer_auth(token.expose())
            .json(report)
            .send()
            .await
            .map_err(|e| CoreError(format!("/activity: {}", e.without_url())))?;
        match r.status() {
            s if s.is_success() => Ok(true),
            reqwest::StatusCode::SERVICE_UNAVAILABLE => Ok(false),
            s => Err(CoreError(format!("/activity: status {s}"))),
        }
    }
}

/// A key of a credential in the caches: a hash, never the value itself.
pub fn credential_key(value: &str) -> [u8; 32] {
    *blake3::hash(value.as_bytes()).as_bytes()
}

struct Timed<V> {
    at: Instant,
    ttl: Duration,
    value: V,
}

/// A small map whose entries live for a bounded time.
struct TtlMap<K, V> {
    entries: Mutex<HashMap<K, Timed<V>>>,
}

impl<K: std::hash::Hash + Eq + Clone, V: Clone> TtlMap<K, V> {
    fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn get(&self, k: &K) -> Option<V> {
        let e = self.entries.lock().expect("cache lock");
        e.get(k)
            .filter(|t| t.at.elapsed() < t.ttl)
            .map(|t| t.value.clone())
    }

    fn put(&self, k: K, v: V, ttl: Duration) {
        let mut e = self.entries.lock().expect("cache lock");
        if e.len() >= CACHE_MAX {
            e.retain(|_, t| t.at.elapsed() < t.ttl);
            if e.len() >= CACHE_MAX {
                e.clear();
            }
        }
        e.insert(
            k,
            Timed {
                at: Instant::now(),
                ttl: ttl.min(Duration::from_secs(5)),
                value: v,
            },
        );
    }

    fn retain(&self, f: impl Fn(&K) -> bool) {
        self.entries.lock().expect("cache lock").retain(|k, _| f(k));
    }
}

/// [`CoreApi`] with the short caches of the access check (see the module docs).
pub struct CoreCache {
    inner: std::sync::Arc<dyn CoreApi>,
    deployments: TtlMap<(TenantId, NodeId, uuid::Uuid), Option<DeploymentInfo>>,
    live_deployments: TtlMap<(TenantId, NodeId), Option<LiveDeploymentInfo>>,
    activate_misses: TtlMap<String, ()>,
    sessions: TtlMap<([u8; 32], AppBinding), Option<SessionInfo>>,
    agents: TtlMap<([u8; 32], AppBinding), AgentAnswer>,
    partner_keys: PartnerAnswers,
}

type PartnerKey = (TenantId, NodeId, uuid::Uuid);

/// The core's answers about partner keys (card B-3a). Unlike [`TtlMap`], an entry ages from the
/// moment its question was sent, an older answer never replaces a newer one, and an answer to a
/// question sent before an invalidation is not kept: so a slow answer from before a revocation
/// cannot bring the key back (Kimi review of B-3a, finding 2).
struct PartnerAnswers {
    state: Mutex<PartnerState>,
}

#[derive(Default)]
struct PartnerState {
    /// Advances at every invalidation.
    epoch: u64,
    entries: HashMap<PartnerKey, PartnerAnswer>,
}

struct PartnerAnswer {
    asked: Instant,
    ttl: Duration,
    value: Option<PartnerKeyInfo>,
}

impl PartnerAnswers {
    fn new() -> Self {
        Self {
            state: Mutex::new(PartnerState::default()),
        }
    }

    fn get(&self, k: &PartnerKey) -> Option<Option<PartnerKeyInfo>> {
        let s = self.state.lock().expect("cache lock");
        s.entries
            .get(k)
            .filter(|a| a.asked.elapsed() < a.ttl)
            .map(|a| a.value.clone())
    }

    /// The epoch to pass to [`Self::put`] with an answer to a question sent now.
    fn epoch(&self) -> u64 {
        self.state.lock().expect("cache lock").epoch
    }

    fn put(
        &self,
        k: PartnerKey,
        v: Option<PartnerKeyInfo>,
        asked: Instant,
        epoch: u64,
        ttl: Duration,
    ) {
        let mut s = self.state.lock().expect("cache lock");
        if s.epoch != epoch {
            return;
        }
        if s.entries.get(&k).is_some_and(|a| a.asked > asked) {
            return;
        }
        if s.entries.len() >= CACHE_MAX {
            s.entries.retain(|_, a| a.asked.elapsed() < a.ttl);
            if s.entries.len() >= CACHE_MAX {
                s.entries.clear();
            }
        }
        s.entries.insert(
            k,
            PartnerAnswer {
                asked,
                ttl: ttl.min(Duration::from_secs(5)),
                value: v,
            },
        );
    }

    fn invalidate(&self, f: impl Fn(&PartnerKey) -> bool) {
        let mut s = self.state.lock().expect("cache lock");
        s.epoch = s.epoch.wrapping_add(1);
        s.entries.retain(|k, _| !f(k));
    }
}

impl CoreCache {
    pub fn new(inner: std::sync::Arc<dyn CoreApi>) -> Self {
        Self {
            inner,
            deployments: TtlMap::new(),
            live_deployments: TtlMap::new(),
            activate_misses: TtlMap::new(),
            sessions: TtlMap::new(),
            agents: TtlMap::new(),
            partner_keys: PartnerAnswers::new(),
        }
    }

    /// The core API without the caches.
    pub fn inner(&self) -> &dyn CoreApi {
        self.inner.as_ref()
    }

    pub async fn deployment(&self, q: &DeploymentQuery) -> CoreResult<Option<DeploymentInfo>> {
        let k = (q.tenant_id, q.app_id, q.deployment_id);
        if let Some(v) = self.deployments.get(&k) {
            return Ok(v);
        }
        let v = self.inner.deployment(q).await?;
        self.deployments.put(k, v.clone(), CHECK_TTL);
        Ok(v)
    }

    pub async fn live_deployment(
        &self,
        q: &LiveDeploymentQuery,
    ) -> CoreResult<Option<LiveDeploymentInfo>> {
        let k = (q.tenant_id, q.app_id);
        if let Some(v) = self.live_deployments.get(&k) {
            return Ok(v);
        }
        let v = self.inner.live_deployment(q).await?;
        self.live_deployments.put(k, v.clone(), CHECK_TTL);
        Ok(v)
    }

    /// Asks the core to activate a `pending_certificate` host. Misses are cached briefly so
    /// unknown hosts do not repeatedly hit the core.
    pub async fn activate_domain(&self, host: &str) -> CoreResult<Option<ActivateDomainAnswer>> {
        let key = host.to_string();
        if self.activate_misses.get(&key).is_some() {
            return Ok(None);
        }
        let res = self
            .inner
            .activate_domain(&ActivateDomainQuery { host: key.clone() })
            .await?;
        if res.is_none() {
            self.activate_misses.put(key, (), REFUSAL_TTL);
        }
        Ok(res)
    }

    /// Forgets cached deployment, live deployment, session and agent answers for an app: they
    /// carry the app's `access`, approval and roles, the `public_role` included (card
    /// PUBROLE-1; Kimi's re-review finding 3). Only the journal hook calls it; the gateway has
    /// no journal feed in production yet (backlog T-190), so there [`CHECK_TTL`] bounds a change.
    pub fn invalidate_live_app(&self, tenant: TenantId, app: NodeId) {
        self.deployments.retain(|k| (k.0, k.1) != (tenant, app));
        self.live_deployments.retain(|k| *k != (tenant, app));
        self.sessions
            .retain(|(_, b)| (b.tenant_id, b.app_id) != (tenant, app));
        self.agents
            .retain(|(_, b)| (b.tenant_id, b.app_id) != (tenant, app));
    }

    pub fn invalidate_domain_miss(&self, host: &str) {
        self.activate_misses.retain(|k| k != host);
    }

    pub async fn session(
        &self,
        binding: &AppBinding,
        secret: &str,
    ) -> CoreResult<Option<SessionInfo>> {
        let k = (credential_key(secret), *binding);
        if let Some(v) = self.sessions.get(&k) {
            return Ok(v);
        }
        let v = self
            .inner
            .session(&SessionRequest {
                binding: *binding,
                session: secret.to_string(),
            })
            .await?;
        let ttl = if v.is_some() { CHECK_TTL } else { REFUSAL_TTL };
        self.sessions.put(k, v.clone(), ttl);
        Ok(v)
    }

    pub async fn agent(&self, binding: &AppBinding, token: &str) -> CoreResult<AgentAnswer> {
        let k = (credential_key(token), *binding);
        if let Some(v) = self.agents.get(&k) {
            return Ok(v);
        }
        let v = self
            .inner
            .agent(&AgentRequest {
                binding: *binding,
                token: token.to_string(),
            })
            .await?;
        self.agents.put(k, v.clone(), CHECK_TTL);
        Ok(v)
    }

    pub async fn partner_key(&self, q: &PartnerKeyQuery) -> CoreResult<Option<PartnerKeyInfo>> {
        let k = (q.tenant_id, q.app_id, q.key_id);
        if let Some(v) = self.partner_keys.get(&k) {
            return Ok(v);
        }
        let asked = Instant::now();
        let epoch = self.partner_keys.epoch();
        let v = self.inner.partner_key(q).await?;
        let ttl = match &v {
            Some(info) if !info.revoked && info.api_open => CHECK_TTL,
            _ => REFUSAL_TTL,
        };
        self.partner_keys.put(k, v.clone(), asked, epoch, ttl);
        Ok(v)
    }

    /// Forgets cached partner key state for `(tenant, key_id)` (on `app.api_key_revoked`).
    pub fn invalidate_partner_key(&self, tenant: TenantId, key_id: uuid::Uuid) {
        self.partner_keys
            .invalidate(|(t, _, id)| *t == tenant && *id == key_id);
    }

    /// Forgets cached partner key state for every key of `(tenant, app)` (on live manifest
    /// changes, rollbacks, or trash).
    pub fn invalidate_app_partner_keys(&self, tenant: TenantId, app: NodeId) {
        self.partner_keys
            .invalidate(|(t, a, _)| *t == tenant && *a == app);
    }

    /// Verifies a short-lived `app_binding` token directly with the core (uncached so
    /// revocations take effect immediately and every call is logged in telemetry; card B-3b).
    pub async fn app_binding(&self, q: &AppBindingQuery) -> CoreResult<AppBindingAnswer> {
        self.inner.app_binding(q).await
    }

    pub async fn redeem(&self, r: &RedeemRequest) -> CoreResult<Option<RedeemResponse>> {
        self.inner.redeem(r).await
    }

    /// Ends a session in the core and forgets its cached answers.
    pub async fn end_session(&self, tenant: TenantId, secret: &str) -> CoreResult<()> {
        let key = credential_key(secret);
        self.sessions.retain(|(k, _)| *k != key);
        self.inner
            .end_session(&EndSessionRequest {
                tenant_id: tenant,
                session: secret.to_string(),
            })
            .await?;
        self.sessions.retain(|(k, _)| *k != key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruum_core::NodeId;
    use ruum_core::identity::app_sign_in::AppEnv;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Counting {
        sessions: AtomicUsize,
        allowed: std::sync::atomic::AtomicBool,
    }

    #[async_trait]
    impl CoreApi for Counting {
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
            self.sessions.fetch_add(1, Ordering::SeqCst);
            Ok(Some(SessionInfo {
                sub: "pairwise:x".into(),
                allowed: self.allowed.load(Ordering::SeqCst),
                roles: vec![],
                admitted: self.allowed.load(Ordering::SeqCst),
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

    #[tokio::test]
    async fn session_answers_are_cached_per_credential_and_binding_and_forgotten_at_logout() {
        let core = std::sync::Arc::new(Counting::default());
        core.allowed.store(true, Ordering::SeqCst);
        let c = CoreCache::new(core.clone());
        let b = AppBinding::live(TenantId::new(), NodeId::new());
        let other = AppBinding::live(b.tenant_id, NodeId::new());
        assert!(c.session(&b, "s1").await.unwrap().unwrap().allowed);
        c.session(&b, "s1").await.unwrap();
        assert_eq!(core.sessions.load(Ordering::SeqCst), 1);
        c.session(&other, "s1").await.unwrap();
        c.session(&b, "s2").await.unwrap();
        assert_eq!(core.sessions.load(Ordering::SeqCst), 3);
        c.end_session(b.tenant_id, "s1").await.unwrap();
        c.session(&b, "s1").await.unwrap();
        assert_eq!(core.sessions.load(Ordering::SeqCst), 4);
        assert!(CHECK_TTL <= Duration::from_secs(5));
    }

    /// A change of an app's settings (its `public_role` among them) drops the cached sessions
    /// of that app, so a signed-in visitor's roles are asked again; other apps keep theirs
    /// (Kimi's re-review of PUBROLE-1, finding 3).
    #[tokio::test]
    async fn an_app_invalidation_forgets_the_sessions_of_that_app_only() {
        let core = std::sync::Arc::new(Counting::default());
        core.allowed.store(true, Ordering::SeqCst);
        let c = CoreCache::new(core.clone());
        let b = AppBinding::live(TenantId::new(), NodeId::new());
        let other = AppBinding::live(b.tenant_id, NodeId::new());
        c.session(&b, "s1").await.unwrap();
        c.session(&other, "s1").await.unwrap();
        assert_eq!(core.sessions.load(Ordering::SeqCst), 2);
        c.invalidate_live_app(b.tenant_id, b.app_id);
        c.session(&b, "s1").await.unwrap();
        assert_eq!(core.sessions.load(Ordering::SeqCst), 3);
        c.session(&other, "s1").await.unwrap();
        assert_eq!(core.sessions.load(Ordering::SeqCst), 3);
    }

    fn info(revoked: bool) -> PartnerKeyInfo {
        PartnerKeyInfo {
            key_id: uuid::Uuid::nil(),
            app_id: NodeId(uuid::Uuid::nil()),
            name: "k".into(),
            api: "orders".into(),
            scopes: vec!["orders.read".into()],
            rate_limit_per_minute: 60,
            expires_at: i64::MAX,
            revoked,
            api_open: true,
        }
    }

    /// A slow answer from before a revocation never replaces a newer refusal, and an answer to
    /// a question sent before an invalidation is not kept (Kimi review of B-3a, finding 2).
    #[test]
    fn a_late_partner_answer_never_brings_a_revoked_key_back() {
        let a = PartnerAnswers::new();
        let k = (TenantId::new(), NodeId::new(), uuid::Uuid::now_v7());
        // Request A asks first; request B asks later and gets the revoked state first.
        let asked_a = Instant::now();
        let epoch_a = a.epoch();
        let asked_b = asked_a + Duration::from_millis(10);
        a.put(k, Some(info(true)), asked_b, a.epoch(), REFUSAL_TTL);
        // A's older "active" answer arrives late: it is dropped.
        a.put(k, Some(info(false)), asked_a, epoch_a, CHECK_TTL);
        assert!(a.get(&k).unwrap().unwrap().revoked);

        // An invalidation while a question is in flight: its answer is not kept.
        let k2 = (k.0, k.1, uuid::Uuid::now_v7());
        let asked = Instant::now();
        let epoch = a.epoch();
        a.invalidate(|(_, _, id)| *id == k2.2);
        a.put(k2, Some(info(false)), asked, epoch, CHECK_TTL);
        assert!(a.get(&k2).is_none());

        // The age counts from the question: an answer older than its TTL is never served.
        let k3 = (k.0, k.1, uuid::Uuid::now_v7());
        let old = Instant::now() - CHECK_TTL;
        a.put(k3, Some(info(false)), old, a.epoch(), CHECK_TTL);
        assert!(a.get(&k3).is_none());
    }
}
