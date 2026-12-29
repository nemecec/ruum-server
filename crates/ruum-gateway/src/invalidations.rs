//! Changes in the core reach the caches of the gateway (card GW-FEED; backlog T-549, T-190,
//! PR1-4, T-209, G1A-1; `ruum_core::gateway_invalidations`).
//!
//! One task ([`spawn_follower`]) waits at the core's internal listener
//! (`GET /internal/gateway/v1/invalidations`, with the gateway's token) for what changed and
//! drops the answers that a change makes wrong ([`Changes`], [`Gateway::drop_changed`]).
//!
//! The time limits of the caches (`CHECK_TTL`, `HOST_TTL`) stay, and no request waits for the
//! feed. So whatever happens to it, a change takes no longer than without it: with a core that
//! does not have it (404, an older release), is gone, slow, or answers nonsense, the gateway goes
//! on as before and asks again later. It also never makes the caches worse: when the core cannot
//! say what changed, the gateway drops everything, but not again within [`DROP_ALL_EVERY`],
//! because the entries end by themselves long before.

use crate::Gateway;
use async_trait::async_trait;
use ruum_core::gateway_invalidations::{
    FeedPage, InvalidationItem, InvalidationKind, MAX_CURSOR_LEN, MAX_WAIT_SECS,
};
use ruum_core::identity::app_sign_in::wire::PREFIX;
use ruum_core::runtime::SecretValue;
use ruum_core::{NodeId, TenantId};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The least time between two questions, so that a workspace that writes all the time costs a
/// few questions in a second.
const ASK_EVERY: Duration = Duration::from_millis(200);
/// Within this time after it dropped everything, a gateway does not do so again.
pub const DROP_ALL_EVERY: Duration = Duration::from_secs(30);
/// How long it waits instead: longer than any entry lives.
const LOST_PAUSE: Duration = Duration::from_secs(5);
/// How often it writes [`FeedMetrics`] to its log.
const REPORT_EVERY: Duration = Duration::from_secs(5 * 60);
/// The longest answer. 512 items are about 200 kB.
const MAX_ANSWER: usize = 1024 * 1024;

/// What one answer of the feed says is wrong now. Each cache is searched once for all of it.
#[derive(Debug, Default)]
pub struct Changes {
    /// Everything of a tenant.
    tenants: HashSet<TenantId>,
    /// Everything of an app.
    apps: HashSet<(TenantId, NodeId)>,
    /// What persons and agents may do, in all apps of a tenant.
    access: HashSet<TenantId>,
    /// What persons may do in an app.
    roles: HashSet<(TenantId, NodeId)>,
    /// Sign-ins that ended, and their apps.
    sessions: HashSet<Uuid>,
    session_apps: HashSet<(TenantId, NodeId)>,
    keys: HashSet<(TenantId, Uuid)>,
    /// Custom domains.
    hosts: HashSet<String>,
    /// The tenants whose "no such app" and "moved" answers are wrong, by their part of the host
    /// name; `all_slugs` when the core did not name one.
    slugs: HashSet<String>,
    all_slugs: bool,
}

impl Changes {
    pub fn of(items: &[InvalidationItem]) -> Self {
        use InvalidationKind as Kind;
        let mut c = Self::default();
        for item in items {
            let tenant = item.tenant_id;
            let app = item.app_id.map(|a| (tenant, a));
            match (Kind::parse(&item.kind), app, item.target_id) {
                (Some(Kind::PartnerKeyRevoked), _, Some(key)) => {
                    c.keys.insert((tenant, key));
                }
                (Some(Kind::AppChanged), Some(app), _) => {
                    c.apps.insert(app);
                    c.slug(item);
                }
                (Some(Kind::AppRolesChanged), Some(app), _) => {
                    c.roles.insert(app);
                }
                (Some(Kind::AppSessionEnded), Some(app), Some(session)) => {
                    c.sessions.insert(session);
                    c.session_apps.insert(app);
                }
                (Some(Kind::DomainChanged), _, _) if item.host.is_some() => {
                    c.hosts.extend(item.host.clone());
                }
                (Some(Kind::TenantAccessChanged), _, _) => {
                    c.access.insert(tenant);
                }
                (Some(Kind::MovedChanged), _, _) => c.slug(item),
                // The whole tenant; also a kind of a newer core, or an item without its ID.
                _ => {
                    c.tenants.insert(tenant);
                    c.hosts.extend(item.host.clone());
                    c.slug(item);
                }
            }
        }
        c
    }

    fn slug(&mut self, item: &InvalidationItem) {
        match &item.tenant_slug {
            Some(slug) => {
                self.slugs.insert(slug.clone());
            }
            None => self.all_slugs = true,
        }
    }

    pub(crate) fn has_app(&self, tenant: TenantId, app: NodeId) -> bool {
        self.tenants.contains(&tenant) || self.apps.contains(&(tenant, app))
    }

    pub(crate) fn has_agent(&self, tenant: TenantId, app: NodeId) -> bool {
        self.has_app(tenant, app) || self.access.contains(&tenant)
    }

    /// `session`: `None` when the core knows no such sign-in, `Some(None)` when it did not say
    /// which one it is (an older release).
    pub(crate) fn has_visitor(
        &self,
        tenant: TenantId,
        app: NodeId,
        session: Option<Option<Uuid>>,
    ) -> bool {
        self.has_agent(tenant, app)
            || self.roles.contains(&(tenant, app))
            || match session {
                Some(Some(id)) => self.sessions.contains(&id),
                Some(None) => self.session_apps.contains(&(tenant, app)),
                None => false,
            }
    }

    /// Anything about who may use which app of a tenant.
    pub(crate) fn has_rights_in(&self, tenant: TenantId) -> bool {
        self.tenants.contains(&tenant)
            || self.access.contains(&tenant)
            || self.apps.iter().chain(&self.roles).any(|a| a.0 == tenant)
    }

    pub(crate) fn has_key(&self, tenant: TenantId, key: Uuid) -> bool {
        self.tenants.contains(&tenant) || self.keys.contains(&(tenant, key))
    }

    pub(crate) fn has_host(&self, host: &str) -> bool {
        self.hosts.contains(host)
    }

    pub(crate) fn has_slug(&self, slug: &str) -> bool {
        self.all_slugs || self.slugs.contains(slug)
    }
}

/// Why the core gave no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeedError {
    /// `404` or `405`: a core of an older release.
    NotThere,
    /// `401` or `403`, or this gateway has no token.
    Refused,
    /// `400`, `414` or `431`: the core does not take the cursor.
    BadCursor,
    Failed(String),
}

impl std::fmt::Display for FeedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotThere => "the core has no feed of changes",
            Self::Refused => "the core refuses the token of this gateway",
            Self::BadCursor => "the core does not take the cursor",
            Self::Failed(why) => why,
        })
    }
}

/// Where the changes come from: [`HttpFeed`], or a fake in tests.
#[async_trait]
pub trait Feed: Send + Sync {
    /// What changed since `cursor`; waits up to `wait` for something. Without a cursor: one that
    /// begins now.
    async fn changes(&self, cursor: Option<&str>, wait: Duration) -> Result<FeedPage, FeedError>;
}

/// The core's internal listener.
pub struct HttpFeed {
    url: String,
    token: Option<SecretValue>,
    client: reqwest::Client,
}

impl HttpFeed {
    /// `base` is `RUUM_GATEWAY_INTERNAL_URL`. No proxies and no redirects: the token goes only
    /// there.
    pub fn new(base: &str, token: Option<SecretValue>) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|e| format!("the client of the feed: {e}"))?;
        Ok(Self {
            url: format!("{}{PREFIX}/invalidations", base.trim_end_matches('/')),
            token,
            client,
        })
    }
}

#[async_trait]
impl Feed for HttpFeed {
    async fn changes(&self, cursor: Option<&str>, wait: Duration) -> Result<FeedPage, FeedError> {
        let failed = |e: reqwest::Error| FeedError::Failed(e.without_url().to_string());
        let token = self.token.as_ref().ok_or(FeedError::Refused)?;
        let wait = wait.as_secs().min(MAX_WAIT_SECS);
        let mut answer = self
            .client
            .get(&self.url)
            .timeout(Duration::from_secs(wait + 5))
            .bearer_auth(token.expose())
            .query(&[
                ("after", cursor.unwrap_or("latest")),
                ("wait", &wait.to_string()),
            ])
            .send()
            .await
            .map_err(failed)?;
        match answer.status().as_u16() {
            200 => {}
            404 | 405 => return Err(FeedError::NotThere),
            401 | 403 => return Err(FeedError::Refused),
            400 | 414 | 431 => return Err(FeedError::BadCursor),
            status => return Err(FeedError::Failed(format!("status {status}"))),
        }
        let mut body = Vec::new();
        while let Some(chunk) = answer.chunk().await.map_err(failed)? {
            if body.len() + chunk.len() > MAX_ANSWER {
                return Err(FeedError::Failed("the answer is too long".into()));
            }
            body.extend_from_slice(&chunk);
        }
        // Not the text of the error: it can quote the answer.
        let page: FeedPage = serde_json::from_slice(&body)
            .map_err(|_| FeedError::Failed("the answer is not a page of changes".into()))?;
        if page.cursor.is_empty() || page.cursor.len() > MAX_CURSOR_LEN {
            return Err(FeedError::Failed("the answer has no good cursor".into()));
        }
        Ok(page)
    }
}

/// How the feed does.
#[derive(Debug, Default)]
pub struct FeedMetrics {
    last_answer: Mutex<Option<Instant>>,
    resyncs: AtomicU64,
    items: AtomicU64,
    errors: AtomicU64,
}

impl FeedMetrics {
    /// How long ago the core gave the last answer; `None`: never. More than [`MAX_WAIT_SECS`]
    /// and a little means that the feed does not work.
    pub fn last_answer_age(&self) -> Option<Duration> {
        let last = *self.last_answer.lock().unwrap_or_else(|e| e.into_inner());
        last.map(|at| at.elapsed())
    }

    /// How often the gateway lost its place in the feed.
    pub fn resyncs(&self) -> u64 {
        self.resyncs.load(Ordering::Relaxed)
    }

    /// How many changes arrived.
    pub fn items(&self) -> u64 {
        self.items.load(Ordering::Relaxed)
    }

    /// How many questions got no answer.
    pub fn errors(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }

    fn report(&self) {
        tracing::info!(
            target: "ruum::gateway",
            last_answer_age_ms = ?self.last_answer_age().map(|a| a.as_millis()),
            resyncs = self.resyncs(),
            items = self.items(),
            errors = self.errors(),
            "the feed of changes"
        );
    }
}

/// The times of a [`Follower`].
#[derive(Clone, Copy, Debug)]
pub struct FollowerConfig {
    /// How long the core may wait for a change.
    pub wait: Duration,
    /// The pause after an error; it doubles up to `max_pause`.
    pub min_pause: Duration,
    pub max_pause: Duration,
    /// The pause when the core has no feed or refuses the token.
    pub rare_pause: Duration,
    /// Up to this long a gateway waits before it drops everything, so that not all gateways send
    /// their questions to the core at once.
    pub spread: Duration,
}

impl Default for FollowerConfig {
    fn default() -> Self {
        Self {
            wait: Duration::from_secs(MAX_WAIT_SECS),
            min_pause: Duration::from_millis(200),
            max_pause: Duration::from_secs(2),
            rare_pause: Duration::from_secs(60),
            spread: Duration::from_millis(500),
        }
    }
}

/// Follows the feed for one gateway.
pub struct Follower {
    config: FollowerConfig,
    cursor: Option<String>,
    /// It has followed before: a new start is a loss.
    began: bool,
    dropped_all: Option<Instant>,
    pause: Duration,
    warned: Option<Instant>,
}

impl Follower {
    pub fn new(config: FollowerConfig) -> Self {
        Self {
            config,
            cursor: None,
            began: false,
            dropped_all: None,
            pause: config.min_pause,
            warned: None,
        }
    }

    /// Asks once and does what the answer says. Returns how long to wait before the next time.
    pub async fn step(&mut self, gw: &Gateway, feed: &dyn Feed) -> Duration {
        let metrics = &gw.feed_metrics;
        let error = match feed.changes(self.cursor.as_deref(), self.config.wait).await {
            // Else it would drop the same entries again and again.
            Ok(page) if !page.items.is_empty() && self.cursor.as_ref() == Some(&page.cursor) => {
                FeedError::Failed("the same changes again".into())
            }
            Ok(page) => {
                *metrics
                    .last_answer
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                self.pause = self.config.min_pause;
                let lost = page.resync || self.cursor.is_none();
                self.cursor = Some(page.cursor);
                if lost {
                    return self.start_again(gw).await;
                }
                if !page.items.is_empty() {
                    metrics
                        .items
                        .fetch_add(page.items.len() as u64, Ordering::Relaxed);
                    gw.drop_changed(Changes::of(&page.items));
                }
                return Duration::ZERO;
            }
            Err(e) => e,
        };
        metrics.errors.fetch_add(1, Ordering::Relaxed);
        if self
            .warned
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(30))
        {
            self.warned = Some(Instant::now());
            tracing::warn!(
                target: "ruum::gateway",
                %error,
                "no answer from the feed of changes; the time limits of the caches hold"
            );
        }
        match error {
            FeedError::NotThere | FeedError::Refused => {
                // Entries from before this pause are gone when it is over, but what changes in
                // the meantime is not known.
                self.cursor = None;
                self.config.rare_pause
            }
            FeedError::BadCursor => {
                self.cursor = None;
                self.next_pause()
            }
            FeedError::Failed(_) => self.next_pause(),
        }
    }

    /// The gateway does not know what changed before its cursor.
    async fn start_again(&mut self, gw: &Gateway) -> Duration {
        let spread = self.config.spread.mul_f64(rand::random());
        if !std::mem::replace(&mut self.began, true) {
            // The core of all gateways can have got its feed just now.
            tokio::time::sleep(spread).await;
            gw.drop_all();
            return Duration::ZERO;
        }
        gw.feed_metrics.resyncs.fetch_add(1, Ordering::Relaxed);
        if self
            .dropped_all
            .is_some_and(|at| at.elapsed() < DROP_ALL_EVERY)
        {
            return LOST_PAUSE;
        }
        tokio::time::sleep(spread).await;
        gw.drop_all();
        self.dropped_all = Some(Instant::now());
        tracing::info!(target: "ruum::gateway", "lost its place in the feed of changes; the caches start again");
        Duration::ZERO
    }

    /// Between half of the pause and all of it: the gateways do not come back all at once.
    fn next_pause(&mut self) -> Duration {
        let pause = self.pause;
        self.pause = (pause * 2).min(self.config.max_pause);
        pause.mul_f64(0.5 + 0.5 * rand::random::<f64>())
    }
}

/// Follows `feed` for `gw`, for ever.
pub fn spawn_follower(
    gw: Arc<Gateway>,
    feed: Arc<dyn Feed>,
    config: FollowerConfig,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut follower = Follower::new(config);
        let mut reported = Instant::now();
        loop {
            let asked = Instant::now();
            let pause = follower.step(&gw, feed.as_ref()).await;
            tokio::time::sleep(pause.max(ASK_EVERY.saturating_sub(asked.elapsed()))).await;
            if reported.elapsed() >= REPORT_EVERY {
                reported = Instant::now();
                gw.feed_metrics.report();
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
    use crate::host::{AppHost, MemoryHostLookup, Resolved, parse};
    use crate::partner::{MemoryPartnerKeyLookup, ResolvedPartnerKey};
    use crate::static_files::NoSiteFiles;
    use crate::token::UserTokenSigner;
    use ruum_core::gateway_invalidations::NewInvalidation;
    use ruum_core::identity::app_sign_in::wire::{
        AgentAnswer, AgentRequest, DeploymentInfo, DeploymentQuery, EndSessionRequest,
        PartnerKeyInfo, PartnerKeyQuery, RedeemRequest, RedeemResponse, SessionInfo,
        SessionRequest,
    };
    use ruum_core::identity::app_sign_in::{AppBinding, AppEnv};
    use ruum_core::journal::EventType;
    use std::collections::VecDeque;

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
                session_id: None,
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
            UserTokenSigner::from_seed("https://ruum.localhost", [1u8; 32]).unwrap(),
            Arc::new(NoSiteFiles),
        )
        .with_custom_domains(domains.clone())
        .with_partner_keys(partners.clone());
        (gw, hosts, domains, partners)
    }

    /// Gives its answers one after the other.
    struct Script {
        answers: Mutex<VecDeque<Result<FeedPage, FeedError>>>,
        cursors: Mutex<Vec<Option<String>>>,
    }

    #[async_trait]
    impl Feed for Script {
        async fn changes(&self, cursor: Option<&str>, _: Duration) -> Result<FeedPage, FeedError> {
            self.cursors.lock().unwrap().push(cursor.map(str::to_owned));
            self.answers.lock().unwrap().pop_front().unwrap()
        }
    }

    fn page(
        cursor: &str,
        resync: bool,
        items: Vec<InvalidationItem>,
    ) -> Result<FeedPage, FeedError> {
        Ok(FeedPage {
            cursor: cursor.into(),
            resync,
            items,
        })
    }

    fn quick() -> FollowerConfig {
        FollowerConfig {
            spread: Duration::ZERO,
            ..FollowerConfig::default()
        }
    }

    /// One tenant with an app, and what a gateway keeps about it.
    struct Tenant {
        id: TenantId,
        app: NodeId,
        key: Uuid,
        hash: [u8; 32],
        host: AppHost,
        missing: AppHost,
        domain: String,
        binding: AppBinding,
    }

    /// What of a [`Tenant`] is in the caches.
    #[derive(Debug, PartialEq, Eq, Clone, Copy)]
    struct Kept {
        host: bool,
        miss: bool,
        domain: bool,
        key: bool,
        session: bool,
        agent: bool,
    }

    const ALL: Kept = Kept {
        host: true,
        miss: true,
        domain: true,
        key: true,
        session: true,
        agent: true,
    };
    const NOTHING: Kept = Kept {
        host: false,
        miss: false,
        domain: false,
        key: false,
        session: false,
        agent: false,
    };

    impl Tenant {
        async fn new(
            slug: &str,
            hosts: &MemoryHostLookup,
            domains: &MemoryCustomDomainLookup,
            partners: &MemoryPartnerKeyLookup,
        ) -> Self {
            let (id, app, key) = (TenantId::new(), NodeId::new(), Uuid::now_v7());
            let host = |app: &str| {
                parse(
                    &format!("{app}.{slug}.ruumapps.localhost"),
                    "ruumapps.localhost",
                )
                .unwrap()
            };
            let t = Self {
                id,
                app,
                key,
                hash: *blake3::hash(slug.as_bytes()).as_bytes(),
                host: host("garden"),
                missing: host("nothing"),
                domain: format!("{slug}.example.ee"),
                binding: AppBinding::live(id, app),
            };
            hosts.set(
                t.host.clone(),
                Resolved {
                    tenant_id: id,
                    app_id: app,
                    deployment_id: Uuid::now_v7(),
                },
            );
            domains.set(
                &t.domain,
                ResolvedDomain {
                    tenant_id: id,
                    app_id: app,
                },
            );
            partners.insert(
                t.hash,
                ResolvedPartnerKey {
                    tenant_id: id,
                    key_id: key,
                },
            );
            t
        }

        async fn warm(&self, gw: &Gateway) {
            gw.hosts.lookup(&self.host).await.unwrap();
            gw.hosts.lookup(&self.missing).await.unwrap();
            gw.domains.lookup(&self.domain).await.unwrap();
            gw.partner_keys.lookup(self.hash).await.unwrap();
            gw.core.session(&self.binding, "cookie").await.unwrap();
            gw.core.agent(&self.binding, "token").await.unwrap();
            assert_eq!(self.kept(gw), ALL);
        }

        fn kept(&self, gw: &Gateway) -> Kept {
            Kept {
                host: gw.hosts.get_cached(&self.host).is_some(),
                miss: gw.hosts.get_cached(&self.missing).is_some(),
                domain: gw.domains.get_cached(&self.domain).is_some(),
                key: gw.partner_keys.get_cached(self.hash).is_some(),
                session: gw.core.cached_session(&self.binding, "cookie").is_some(),
                agent: gw.core.cached_agent(&self.binding, "token").is_some(),
            }
        }
    }

    /// Each kind of change drops what it makes wrong, and nothing of another tenant.
    #[tokio::test]
    async fn a_change_drops_what_it_makes_wrong_and_nothing_else() {
        let (gw, hosts, domains, partners) = test_gateway();
        let a = Tenant::new("acme", &hosts, &domains, &partners).await;
        let b = Tenant::new("beta", &hosts, &domains, &partners).await;
        let unknown = InvalidationItem {
            kind: "kind_31".into(),
            ..NewInvalidation::tenant_apps_changed(a.id).item(None)
        };
        let no_app = Kept {
            host: false,
            miss: false,
            domain: false,
            session: false,
            agent: false,
            ..ALL
        };
        let no_visitor = Kept {
            session: false,
            ..ALL
        };
        let cases = [
            (
                NewInvalidation::partner_key_revoked(a.id, Some(a.app), a.key),
                Kept { key: false, ..ALL },
            ),
            (NewInvalidation::app_changed(a.id, a.app), no_app),
            (NewInvalidation::app_roles_changed(a.id, a.app), no_visitor),
            (
                NewInvalidation::domain_changed(a.id, Some(a.app), Some("ACME.example.ee.")),
                Kept {
                    domain: false,
                    ..ALL
                },
            ),
            (
                NewInvalidation::tenant_access_changed(a.id),
                Kept {
                    agent: false,
                    ..no_visitor
                },
            ),
            (NewInvalidation::tenant_apps_changed(a.id), NOTHING),
            // The core of these tests does not name the session, as one of an older release.
            (
                NewInvalidation::app_session_ended(a.id, a.app, Uuid::now_v7()),
                no_visitor,
            ),
            (
                NewInvalidation::moved_changed(a.id),
                Kept { miss: false, ..ALL },
            ),
        ]
        .map(|(change, kept)| (change.item(Some("acme".into())), kept))
        .into_iter()
        .chain([(
            InvalidationItem {
                tenant_slug: Some("acme".into()),
                ..unknown
            },
            NOTHING,
        )]);
        for (item, kept) in cases {
            a.warm(&gw).await;
            b.warm(&gw).await;
            gw.drop_changed(Changes::of(std::slice::from_ref(&item)));
            assert_eq!(a.kept(&gw), kept, "{}", item.kind);
            assert_eq!(b.kept(&gw), ALL, "{}: the other tenant", item.kind);
        }
    }

    /// A sign-in that ended is dropped by its ID; other visitors of the app stay.
    #[test]
    fn a_session_that_ended_drops_only_itself() {
        let (t, app, session) = (TenantId::new(), NodeId::new(), Uuid::now_v7());
        let c = Changes::of(&[NewInvalidation::app_session_ended(t, app, session).item(None)]);
        assert!(c.has_visitor(t, app, Some(Some(session))));
        assert!(!c.has_visitor(t, app, Some(Some(Uuid::now_v7()))));
        assert!(c.has_visitor(t, app, Some(None)));
        assert!(!c.has_visitor(t, app, None));
        assert!(!c.has_visitor(t, NodeId::new(), Some(None)));
    }

    /// The journal events of W-5 and B-3a: a domain that is added drops both answers about its
    /// host (backlog T-209).
    #[tokio::test]
    async fn a_new_domain_drops_the_miss_of_the_lookup_and_of_the_activation() {
        let (gw, _, domains, _) = test_gateway();
        let (t, app) = (TenantId::new(), NodeId::new());
        assert_eq!(gw.domains.lookup("new.example.ee").await.unwrap(), None);
        gw.core.activate_domain("new.example.ee").await.unwrap();
        assert!(gw.core.is_activate_miss_cached("new.example.ee"));
        let r = ResolvedDomain {
            tenant_id: t,
            app_id: app,
        };
        domains.set("new.example.ee", r);
        let data = serde_json::json!({ "domain_id": Uuid::now_v7(), "host": "new.example.ee" });
        gw.on_journal_event(t, app, EventType::AppDomainAdded, &data);
        assert!(!gw.core.is_activate_miss_cached("new.example.ee"));
        assert_eq!(gw.domains.lookup("new.example.ee").await.unwrap(), Some(r));
        domains.remove("new.example.ee");
        gw.on_journal_event(t, app, EventType::AppDomainRemoved, &data);
        assert_eq!(gw.domains.lookup("new.example.ee").await.unwrap(), None);
    }

    /// A core that says the same for ever does not keep the caches empty.
    #[tokio::test]
    async fn the_same_changes_again_drop_nothing() {
        let (gw, hosts, domains, partners) = test_gateway();
        let a = Tenant::new("acme", &hosts, &domains, &partners).await;
        let again = || {
            let item = NewInvalidation::tenant_apps_changed(a.id).item(Some("acme".into()));
            page("c1", false, vec![item])
        };
        let feed = Script {
            answers: Mutex::new(vec![page("c0", false, vec![]), again(), again(), again()].into()),
            cursors: Mutex::default(),
        };
        let mut f = Follower::new(quick());
        f.step(&gw, &feed).await;
        a.warm(&gw).await;
        assert_eq!(f.step(&gw, &feed).await, Duration::ZERO);
        assert_ne!(a.kept(&gw), ALL);
        a.warm(&gw).await;
        for _ in 0..2 {
            assert!(f.step(&gw, &feed).await > Duration::ZERO);
            assert_eq!(a.kept(&gw), ALL);
        }
        assert_eq!(gw.feed_metrics.errors(), 2);
    }

    /// A core without the feed, an upgrade, a loss, a rollback, errors: the gateway keeps its
    /// entries while it hears nothing, and starts again when it does.
    #[tokio::test]
    async fn the_gateway_goes_on_without_the_feed_and_finds_back_to_it() {
        let (gw, hosts, domains, partners) = test_gateway();
        let a = Tenant::new("acme", &hosts, &domains, &partners).await;
        let feed = Script {
            answers: Mutex::new(
                vec![
                    Err(FeedError::NotThere),
                    page("c1", false, vec![]),
                    Err(FeedError::Failed("status 500".into())),
                    Err(FeedError::Failed("status 500".into())),
                    page("c2", false, vec![]),
                    page("c3", true, vec![]),
                    page("c4", true, vec![]),
                    Err(FeedError::BadCursor),
                    page("c5", false, vec![]),
                    Err(FeedError::Refused),
                    Err(FeedError::NotThere),
                ]
                .into(),
            ),
            cursors: Mutex::default(),
        };
        let mut f = Follower::new(quick());
        let rare = quick().rare_pause;

        a.warm(&gw).await;
        // An older core: nothing is dropped, and the next question is a minute away.
        assert_eq!(f.step(&gw, &feed).await, rare);
        assert_eq!(a.kept(&gw), ALL);
        assert_eq!(gw.feed_metrics.last_answer_age(), None);
        // The first answer: what came before it is not known.
        assert_eq!(f.step(&gw, &feed).await, Duration::ZERO);
        assert_eq!(a.kept(&gw), NOTHING);
        assert!(gw.feed_metrics.last_answer_age().unwrap() < Duration::from_secs(5));
        assert_eq!(gw.feed_metrics.resyncs(), 0);
        a.warm(&gw).await;
        // Errors: the entries and the cursor stay, the pause grows.
        let (first, second) = (f.step(&gw, &feed).await, f.step(&gw, &feed).await);
        assert!(first >= Duration::from_millis(100) && first <= Duration::from_millis(200));
        assert!(second >= Duration::from_millis(200) && second <= Duration::from_millis(400));
        assert_eq!(f.step(&gw, &feed).await, Duration::ZERO);
        assert_eq!(a.kept(&gw), ALL);
        // The core cannot say what changed.
        assert_eq!(f.step(&gw, &feed).await, Duration::ZERO);
        assert_eq!(a.kept(&gw), NOTHING);
        assert_eq!(gw.feed_metrics.resyncs(), 1);
        // It says so again and again: the caches still work, as without a feed.
        a.warm(&gw).await;
        assert_eq!(f.step(&gw, &feed).await, LOST_PAUSE);
        assert_eq!(a.kept(&gw), ALL);
        assert_eq!(gw.feed_metrics.resyncs(), 2);
        // A cursor that the core does not take is not sent again.
        assert!(f.step(&gw, &feed).await <= quick().max_pause);
        assert_eq!(f.step(&gw, &feed).await, LOST_PAUSE);
        // The token is refused, then a rollback of the core.
        assert_eq!(f.step(&gw, &feed).await, rare);
        assert_eq!(f.step(&gw, &feed).await, rare);
        assert_eq!(a.kept(&gw), ALL);
        assert_eq!(gw.feed_metrics.errors(), 6);
        let cursors = feed.cursors.lock().unwrap();
        let sent: Vec<_> = cursors.iter().map(|c| c.as_deref()).collect();
        assert_eq!(
            sent,
            [
                None,
                None,
                Some("c1"),
                Some("c1"),
                Some("c1"),
                Some("c2"),
                Some("c3"),
                Some("c4"),
                None,
                Some("c5"),
                None
            ]
        );
        const { assert!(LOST_PAUSE.as_secs() > crate::core_api::CHECK_TTL.as_secs()) };
    }
}
