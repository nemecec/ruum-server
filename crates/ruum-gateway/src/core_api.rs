//! The small internal API of the core that the gateway asks (decision 0006-1; the routes are in
//! `ruum-api`'s internal listener, the types in `ruum_core::identity::app_sign_in::wire`).
//!
//! [`CoreApi`] is the module border: [`HttpCore`] talks to the core's internal listener
//! (`RUUM_GATEWAY_INTERNAL_URL`), tests use any other implementation. [`CoreCache`] keeps the
//! answers that the access check needs for at most [`CHECK_TTL`] per visitor and app, so a
//! removed right or role, a sign-out of Ruum and a withdrawn public approval stop working within
//! 5 seconds (card G-1a). Errors fail closed: the request gets the gateway's `503` page.

use crate::cache::LruTtlMap;
use crate::invalidations::Changes;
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
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long the gateway keeps an answer of the access check (at most 5 s, card G-1a).
pub const CHECK_TTL: Duration = Duration::from_secs(3);
/// How long it keeps a refusal (a cookie or token that the core does not know).
pub const REFUSAL_TTL: Duration = Duration::from_secs(1);
/// How long a report of activity may take (card LR-2): less than the time between two reports.
const ACTIVITY_TIMEOUT: Duration =
    Duration::from_secs(ruum_core::identity::app_sign_in::wire::ACTIVITY_TIMEOUT_SECS);
/// Provisional (backlog G1A-3): the most cached answers of each kind before dropping the oldest
/// entries.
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

/// A small map whose entries live for a bounded time ([`LruTtlMap`]).
struct TtlMap<K, V> {
    inner: LruTtlMap<K, V>,
}

impl<K: std::hash::Hash + Eq + Clone + Send + 'static, V: Clone + 'static> TtlMap<K, V> {
    fn new(max: usize) -> Self {
        Self {
            inner: LruTtlMap::new(max),
        }
    }

    fn epoch(&self) -> u64 {
        self.inner.epoch()
    }

    fn get(&self, k: &K) -> Option<V> {
        self.inner.get(k)
    }

    fn put_checked(&self, k: K, v: V, asked: Instant, epoch: u64, ttl: Duration) {
        self.inner
            .put_checked(k, v, ttl.min(Duration::from_secs(5)), asked, epoch);
    }

    fn drop_where(&self, wrong: impl Fn(&K, &V) -> bool + Send + 'static) {
        self.inner.drop_where(wrong);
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
    /// The rechecks of calls of apps that passed (card LR-3), by the token and the called app.
    app_rechecks: TtlMap<([u8; 32], TenantId, NodeId), AppBindingAnswer>,
}

type PartnerKey = (TenantId, NodeId, uuid::Uuid);

/// The core's answers about partner keys (card B-3a). An entry ages from the moment its question
/// was sent, an older answer never replaces a newer one, and an answer to a question sent before
/// a revocation is not kept: so a slow answer cannot bring the key back (Kimi review of B-3a,
/// finding 2).
type PartnerAnswers = TtlMap<PartnerKey, Option<PartnerKeyInfo>>;

impl CoreCache {
    pub fn new(inner: std::sync::Arc<dyn CoreApi>) -> Self {
        Self::with_max(inner, CACHE_MAX)
    }

    pub fn with_max(inner: std::sync::Arc<dyn CoreApi>, max: usize) -> Self {
        Self {
            inner,
            deployments: TtlMap::new(max),
            live_deployments: TtlMap::new(max),
            activate_misses: TtlMap::new(max),
            sessions: TtlMap::new(max),
            agents: TtlMap::new(max),
            partner_keys: PartnerAnswers::new(max),
            app_rechecks: TtlMap::new(max),
        }
    }

    /// Whether a recent negative `activate_domain` answer is cached for `host`.
    pub fn is_activate_miss_cached(&self, host: &str) -> bool {
        self.activate_misses.get(&host.to_string()).is_some()
    }

    /// Returns a live cached session answer without hitting the core.
    pub fn cached_session(
        &self,
        binding: &AppBinding,
        secret: &str,
    ) -> Option<Option<SessionInfo>> {
        let k = (credential_key(secret), *binding);
        self.sessions.get(&k)
    }

    /// Returns a live cached agent answer without hitting the core.
    pub fn cached_agent(&self, binding: &AppBinding, token: &str) -> Option<AgentAnswer> {
        let k = (credential_key(token), *binding);
        self.agents.get(&k)
    }

    /// Returns a live cached partner-key core answer without hitting the core.
    pub fn cached_partner_key(&self, q: &PartnerKeyQuery) -> Option<Option<PartnerKeyInfo>> {
        let k = (q.tenant_id, q.app_id, q.key_id);
        self.partner_keys.get(&k)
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
        let asked = Instant::now();
        let epoch = self.deployments.epoch();
        let v = self.inner.deployment(q).await?;
        self.deployments
            .put_checked(k, v.clone(), asked, epoch, CHECK_TTL);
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
        let asked = Instant::now();
        let epoch = self.live_deployments.epoch();
        let v = self.inner.live_deployment(q).await?;
        self.live_deployments
            .put_checked(k, v.clone(), asked, epoch, CHECK_TTL);
        Ok(v)
    }

    /// Asks the core to activate a `pending_certificate` host. Misses are cached briefly so
    /// unknown hosts do not repeatedly hit the core.
    pub async fn activate_domain(&self, host: &str) -> CoreResult<Option<ActivateDomainAnswer>> {
        let key = host.to_string();
        if self.activate_misses.get(&key).is_some() {
            return Ok(None);
        }
        let asked = Instant::now();
        let epoch = self.activate_misses.epoch();
        let res = self
            .inner
            .activate_domain(&ActivateDomainQuery { host: key.clone() })
            .await?;
        if res.is_none() {
            self.activate_misses
                .put_checked(key, (), asked, epoch, REFUSAL_TTL);
        }
        Ok(res)
    }

    /// Forgets the answers that `changes` make wrong.
    pub(crate) fn drop_changed(&self, changes: &Arc<Changes>) {
        let c = changes.clone();
        self.deployments.drop_where(move |k, _| c.has_app(k.0, k.1));
        let c = changes.clone();
        self.live_deployments
            .drop_where(move |k, _| c.has_app(k.0, k.1));
        let c = changes.clone();
        self.activate_misses
            .drop_where(move |host, ()| c.has_host(host));
        let c = changes.clone();
        self.sessions.drop_where(move |(_, b), info| {
            let session = info.as_ref().map(|i| i.session_id);
            c.has_visitor(b.tenant_id, b.app_id, session)
        });
        let c = changes.clone();
        self.agents
            .drop_where(move |(_, b), _| c.has_agent(b.tenant_id, b.app_id));
        let c = changes.clone();
        self.partner_keys
            .drop_where(move |(t, a, key), _| c.has_app(*t, *a) || c.has_key(*t, *key));
        // Two apps and perhaps a person: any of them can have changed.
        let c = changes.clone();
        self.app_rechecks
            .drop_where(move |(_, t, _), _| c.has_rights_in(*t));
    }

    /// Forgets the answers about an app: its deployments, sessions and agents. They carry the
    /// app's `access`, approval and roles, the `public_role` included (card PUBROLE-1).
    pub fn invalidate_live_app(&self, tenant: TenantId, app: NodeId) {
        self.deployments
            .drop_where(move |k, _| (k.0, k.1) == (tenant, app));
        self.live_deployments
            .drop_where(move |k, _| *k == (tenant, app));
        self.sessions
            .drop_where(move |(_, b), _| (b.tenant_id, b.app_id) == (tenant, app));
        self.agents
            .drop_where(move |(_, b), _| (b.tenant_id, b.app_id) == (tenant, app));
        self.app_rechecks
            .drop_where(move |(_, t, _), _| *t == tenant);
    }

    /// Forgets every cached core answer (on feed resync).
    pub fn invalidate_all(&self) {
        self.deployments.inner.clear();
        self.live_deployments.inner.clear();
        self.activate_misses.inner.clear();
        self.sessions.inner.clear();
        self.agents.inner.clear();
        self.partner_keys.inner.clear();
        self.app_rechecks.inner.clear();
    }

    pub fn invalidate_domain_miss(&self, host: &str) {
        self.activate_misses.inner.remove(&host.to_string());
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
        let asked = Instant::now();
        let epoch = self.sessions.epoch();
        let v = self
            .inner
            .session(&SessionRequest {
                binding: *binding,
                session: secret.to_string(),
            })
            .await?;
        let ttl = if v.is_some() { CHECK_TTL } else { REFUSAL_TTL };
        self.sessions.put_checked(k, v.clone(), asked, epoch, ttl);
        Ok(v)
    }

    pub async fn agent(&self, binding: &AppBinding, token: &str) -> CoreResult<AgentAnswer> {
        let k = (credential_key(token), *binding);
        if let Some(v) = self.agents.get(&k) {
            return Ok(v);
        }
        let asked = Instant::now();
        let epoch = self.agents.epoch();
        let v = self
            .inner
            .agent(&AgentRequest {
                binding: *binding,
                token: token.to_string(),
            })
            .await?;
        self.agents
            .put_checked(k, v.clone(), asked, epoch, CHECK_TTL);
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
        self.partner_keys
            .put_checked(k, v.clone(), asked, epoch, ttl);
        Ok(v)
    }

    /// Verifies a short-lived `app_binding` token directly with the core (uncached so
    /// revocations take effect immediately and every call is logged in telemetry; card B-3b).
    ///
    /// Only a recheck of what is open keeps its "yes" for [`CHECK_TTL`], as the other kinds of
    /// visitors do: each costs the core several reads. A new call never gets that answer: it also
    /// passes a token that has ended (card LR-3).
    pub async fn app_binding(&self, q: &AppBindingQuery) -> CoreResult<AppBindingAnswer> {
        if !q.recheck {
            return self.inner.app_binding(q).await;
        }
        let k = (credential_key(&q.token), q.tenant_id, q.app_id);
        if let Some(v) = self.app_rechecks.get(&k) {
            return Ok(v);
        }
        let asked = Instant::now();
        let epoch = self.app_rechecks.epoch();
        let v = self.inner.app_binding(q).await?;
        if matches!(v, AppBindingAnswer::Allowed(_)) {
            self.app_rechecks
                .put_checked(k, v.clone(), asked, epoch, CHECK_TTL);
        }
        Ok(v)
    }

    pub async fn redeem(&self, r: &RedeemRequest) -> CoreResult<Option<RedeemResponse>> {
        self.inner.redeem(r).await
    }

    /// Ends a session in the core and forgets its cached answers.
    pub async fn end_session(&self, tenant: TenantId, secret: &str) -> CoreResult<()> {
        let key = credential_key(secret);
        self.sessions.drop_where(move |(k, _), _| *k == key);
        self.inner
            .end_session(&EndSessionRequest {
                tenant_id: tenant,
                session: secret.to_string(),
            })
            .await?;
        self.sessions.drop_where(move |(k, _), _| *k == key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruum_core::NodeId;
    use ruum_core::identity::app_sign_in::AppEnv;
    use ruum_core::identity::app_sign_in::wire::AppBindingInfo;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Counting {
        sessions: AtomicUsize,
        allowed: std::sync::atomic::AtomicBool,
        app_calls: AtomicUsize,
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
                session_id: None,
            }))
        }
        async fn app_binding(&self, _: &AppBindingQuery) -> CoreResult<AppBindingAnswer> {
            self.app_calls.fetch_add(1, Ordering::SeqCst);
            if !self.allowed.load(Ordering::SeqCst) {
                return Ok(AppBindingAnswer::Forbidden);
            }
            Ok(AppBindingAnswer::Allowed(AppBindingInfo {
                caller_principal: uuid::Uuid::nil(),
                caller_app_id: NodeId(uuid::Uuid::nil()),
                api: "orders".into(),
                scopes: vec!["orders.read".into()],
                on_behalf_of: None,
                chain: Vec::new(),
                expires_at: 0,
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

    /// Card LR-3: the rechecks of an open call of an app share an answer for a moment. A new call
    /// always asks, and a change in the workspace empties it.
    #[tokio::test]
    async fn only_rechecks_of_app_calls_are_cached() {
        use crate::invalidations::Changes;
        use ruum_core::gateway_invalidations::NewInvalidation;
        let core = std::sync::Arc::new(Counting::default());
        core.allowed.store(true, Ordering::SeqCst);
        let c = CoreCache::new(core.clone());
        let q = |recheck| AppBindingQuery {
            tenant_id: TenantId(uuid::Uuid::from_u128(1)),
            app_id: NodeId(uuid::Uuid::from_u128(2)),
            token: "t".into(),
            recheck,
        };
        let asked = async |q: AppBindingQuery| {
            let before = core.app_calls.load(Ordering::SeqCst);
            c.app_binding(&q).await.unwrap();
            core.app_calls.load(Ordering::SeqCst) - before
        };
        assert_eq!(asked(q(false)).await, 1);
        assert_eq!(asked(q(true)).await, 1, "a new call fed the rechecks");
        assert_eq!(asked(q(true)).await, 0);
        assert_eq!(asked(q(false)).await, 1, "a new call got a recheck's yes");
        for other in [
            AppBindingQuery {
                token: "u".into(),
                ..q(true)
            },
            AppBindingQuery {
                app_id: NodeId::new(),
                ..q(true)
            },
            AppBindingQuery {
                tenant_id: TenantId::new(),
                ..q(true)
            },
        ] {
            assert_eq!(asked(other).await, 1);
        }
        // The calling app or a person of the same workspace; another workspace changes nothing.
        let change = |i: NewInvalidation| Arc::new(Changes::of(&[i.item(None)]));
        let tenant = q(true).tenant_id;
        c.drop_changed(&change(NewInvalidation::app_changed(
            TenantId::new(),
            NodeId::new(),
        )));
        assert_eq!(asked(q(true)).await, 0);
        for i in [
            NewInvalidation::app_changed(tenant, NodeId::new()),
            NewInvalidation::app_roles_changed(tenant, NodeId::new()),
        ] {
            c.drop_changed(&change(i));
            assert_eq!(asked(q(true)).await, 1);
        }
        c.invalidate_all();
        assert_eq!(asked(q(true)).await, 1);
        // A "no" is not kept.
        core.allowed.store(false, Ordering::SeqCst);
        c.invalidate_all();
        assert_eq!(asked(q(true)).await, 1);
        assert_eq!(asked(q(true)).await, 1);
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
        let a = PartnerAnswers::new(CACHE_MAX);
        let k = (TenantId::new(), NodeId::new(), uuid::Uuid::now_v7());
        // Request A asks first; request B asks later and gets the revoked state first.
        let asked_a = Instant::now();
        let epoch_a = a.epoch();
        let asked_b = asked_a + Duration::from_millis(10);
        a.put_checked(k, Some(info(true)), asked_b, a.epoch(), REFUSAL_TTL);
        // A's older "active" answer arrives late: it is dropped.
        a.put_checked(k, Some(info(false)), asked_a, epoch_a, CHECK_TTL);
        assert!(a.get(&k).unwrap().unwrap().revoked);

        // An invalidation while a question is in flight: its answer is not kept.
        let k2 = (k.0, k.1, uuid::Uuid::now_v7());
        let asked = Instant::now();
        let epoch = a.epoch();
        a.drop_where(move |(_, _, id), _| *id == k2.2);
        a.put_checked(k2, Some(info(false)), asked, epoch, CHECK_TTL);
        assert!(a.get(&k2).is_none());

        // The age counts from the question: an answer older than its TTL is never served.
        let k3 = (k.0, k.1, uuid::Uuid::now_v7());
        let old = Instant::now() - CHECK_TTL;
        a.put_checked(k3, Some(info(false)), old, a.epoch(), CHECK_TTL);
        assert!(a.get(&k3).is_none());
    }

    /// Backlog G1A-3: full session and partner-key core caches drop old entries and never clear
    /// all at once.
    #[tokio::test]
    async fn a_full_core_cache_drops_old_entries_and_never_clears_at_once() {
        let core = std::sync::Arc::new(Counting::default());
        core.allowed.store(true, Ordering::SeqCst);
        let c = CoreCache::with_max(core.clone(), 4);
        let b = AppBinding::live(TenantId::new(), NodeId::new());
        c.session(&b, "hot-session").await.unwrap();
        assert_eq!(core.sessions.load(Ordering::SeqCst), 1);
        for i in 0..20 {
            c.session(&b, &format!("cold-{i}")).await.unwrap();
            assert!(c.cached_session(&b, "hot-session").is_some());
        }
        // 1 for hot + 20 for cold: hot stayed cached.
        assert_eq!(core.sessions.load(Ordering::SeqCst), 21);

        // PartnerAnswers drops oldest entries without clearing hot entries.
        let a = PartnerAnswers::new(4);
        let t = TenantId::new();
        let app = NodeId::new();
        let hot = (t, app, uuid::Uuid::now_v7());
        let now = Instant::now();
        a.put_checked(hot, Some(info(false)), now, a.epoch(), CHECK_TTL);
        for _ in 0..20 {
            let cold = (t, app, uuid::Uuid::now_v7());
            a.put_checked(cold, Some(info(false)), now, a.epoch(), CHECK_TTL);
            assert!(a.get(&hot).is_some());
        }
        assert_eq!(a.inner.len(), 4);
    }

    /// Rule 4 (PR1-4): if an invalidation arrives while a `deployment` or `session` lookup is in
    /// flight, the stale answer must not be stored in the cache when it returns.
    #[tokio::test]
    async fn late_core_answer_from_before_invalidation_is_not_stored() {
        use std::sync::Mutex;
        use tokio::sync::Notify;

        struct GatedCore {
            entered: Notify,
            release: Notify,
            public_role: Mutex<Option<String>>,
            calls: AtomicUsize,
        }

        #[async_trait]
        impl CoreApi for GatedCore {
            async fn deployment(&self, _: &DeploymentQuery) -> CoreResult<Option<DeploymentInfo>> {
                let n = self.calls.fetch_add(1, Ordering::SeqCst);
                let role = self.public_role.lock().unwrap().clone();
                if n == 0 {
                    self.entered.notify_one();
                    self.release.notified().await;
                }
                Ok(Some(DeploymentInfo {
                    environment: AppEnv::Live,
                    access: "public".into(),
                    public_approved: true,
                    public_role: role,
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
                Ok(None)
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

        let core = Arc::new(GatedCore {
            entered: Notify::new(),
            release: Notify::new(),
            public_role: Mutex::new(Some("visitor".into())),
            calls: AtomicUsize::new(0),
        });
        let cache = Arc::new(CoreCache::new(core.clone()));
        let q = DeploymentQuery {
            tenant_id: TenantId::new(),
            app_id: NodeId::new(),
            deployment_id: uuid::Uuid::now_v7(),
        };

        // Start a request that captures the old `public_role = Some("visitor")` before pausing.
        let cache_bg = cache.clone();
        let q_bg = q.clone();
        let inflight = tokio::spawn(async move { cache_bg.deployment(&q_bg).await.unwrap() });
        core.entered.notified().await;

        // The owner clears `public_role` and the invalidation arrives while `inflight` is waiting.
        *core.public_role.lock().unwrap() = None;
        cache.invalidate_live_app(q.tenant_id, q.app_id);

        // Now the old answer returns: it must NOT populate the cache.
        core.release.notify_one();
        let old = inflight.await.unwrap().unwrap();
        assert_eq!(old.public_role.as_deref(), Some("visitor"));

        // The next request misses the cache and sees the cleared `public_role = None`.
        let fresh = cache.deployment(&q).await.unwrap().unwrap();
        assert_eq!(fresh.public_role, None);
        assert_eq!(core.calls.load(Ordering::SeqCst), 2);
    }
}
