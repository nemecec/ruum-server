//! In-memory implementations of the identity, tenants and agents area, for unit tests and for
//! running without Docker.
//!
//! The four stores of the area ([`MemoryIdentityStore`], [`crate::tenants::memory::MemoryTenantStore`],
//! [`crate::agents::memory::MemoryAgentStore`], [`crate::agents::oauth::MemoryOAuthServer`]) share one
//! [`MemoryArea`], as the Postgres stores share one database. [`MemoryArea::new`] takes the
//! stores of other areas that this area calls ([`MemoryDeps`]); each one is optional, so a store
//! can run alone in a unit test.

use super::*;
use crate::agents::Agent;
use crate::agents::oauth::OAuthClient;
use crate::audit::AuditLog;
use crate::authz::{Authz, RelationshipUpdate};
use crate::ids::{AgentKeyId, InvitationId, NodeId};
use crate::journal::Journal;
use crate::nodes::NodeStore;
use crate::paging::{Cursor, Page, PageRequest};
use crate::tenants::mail::{Mailer, MemoryMailer};
use crate::tenants::{Invitation, MemberCleanup, MemberRole, RootCreated, Tenant};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

/// The stores of other areas that the in-memory stores of this area call.
#[derive(Clone)]
pub struct MemoryDeps {
    /// Signs access tokens (key exchange, OAuth) and seals OAuth requests.
    pub tokens: Arc<dyn TokenIssuer>,
    /// The relationship engine: tenant, membership and agent tuples.
    pub authz: Option<Arc<dyn Authz>>,
    /// Checks that a scope subtree is a node of the tenant (`NodeStore::ancestors`).
    pub nodes: Option<Arc<dyn NodeStore>>,
    /// Agent activity reads the journal.
    pub journal: Option<Arc<dyn Journal>>,
    /// Membership, agent and key changes are audited.
    pub audit: Option<Arc<dyn AuditLog>>,
    /// Invitation emails.
    pub mailer: Arc<dyn Mailer>,
    /// Tells the in-memory node store about a new tenant root.
    pub root_created: Option<Arc<dyn RootCreated>>,
    /// The sharing side of `removeMember` and `acceptInvitation`.
    pub member_cleanup: Option<Arc<dyn MemberCleanup>>,
    /// The public URL of the web UI, for links in emails.
    pub public_url: String,
    /// In-memory gateway invalidation feed (card GW-FEED).
    pub gateway_invalidations:
        Option<Arc<crate::gateway_invalidations::memory::MemoryGatewayInvalidations>>,
}

impl Default for MemoryDeps {
    fn default() -> Self {
        Self {
            tokens: Arc::new(MemoryTokenIssuer::default()),
            authz: None,
            nodes: None,
            journal: None,
            audit: None,
            mailer: Arc::new(MemoryMailer::default()),
            root_created: None,
            member_cleanup: None,
            public_url: "https://ruum.localhost".into(),
            gateway_invalidations: None,
        }
    }
}

pub(crate) struct UserRow {
    pub user: User,
    pub preferences: UserPreferences,
}

pub(crate) struct SessionRow {
    pub session: Session,
    pub secret_hash: [u8; 32],
    pub ended_at: Option<OffsetDateTime>,
    /// The identity of the sign-in that made the session (card ADMIN-1), if known.
    pub identity_id: Option<Uuid>,
}

impl SessionRow {
    /// Whether the session lives at `now`: the rule of `SESSION_LIVES` of the Postgres store.
    fn lives(&self, now: OffsetDateTime) -> bool {
        self.ended_at.is_none()
            && self.session.expires_at > now
            && session_last_day(self.session.created_at) > now
    }
}

pub(crate) struct AppPasswordRow {
    pub pw: AppPassword,
    pub user_id: UserId,
    pub secret_hash: [u8; 32],
    /// When `auth.app_password_used` was last written for it.
    pub audited_at: Option<OffsetDateTime>,
}

pub(crate) struct MembershipRow {
    pub role: MemberRole,
    /// The content role of a member (decision 0003-1); `None` unless `role` is `member`.
    pub content_role: Option<crate::authz::Role>,
    pub joined_at: OffsetDateTime,
    /// The join or the last change of the role (`memberships.updated_at` in Postgres).
    pub role_since: OffsetDateTime,
    /// When the member's role or content role was last lowered (`memberships.role_lowered_at` in
    /// Postgres; card INV-ROLE).
    pub role_lowered_at: Option<OffsetDateTime>,
    /// Insertion order, for stable member lists.
    pub order: u64,
}

pub(crate) struct InvitationRow {
    pub inv: Invitation,
    pub token_hash: [u8; 32],
    pub revoked_at: Option<OffsetDateTime>,
    pub accepted_by: Option<UserId>,
}

pub(crate) struct KeyRow {
    pub key: crate::agents::AgentKey,
    pub tenant_id: TenantId,
    pub hash: [u8; 32],
}

pub(crate) struct OAuthGrantRow {
    pub id: Uuid,
    pub tenant_id: TenantId,
    pub agent_id: AgentId,
    pub client_id: String,
    pub audience: String,
    pub refresh_hash: Option<[u8; 32]>,
    /// The hashes of the spent refresh tokens of the grant and when each was spent
    /// (`agent_oauth_spent_tokens`).
    pub spent_refresh: Vec<([u8; 32], OffsetDateTime)>,
    pub refresh_expires_at: Option<OffsetDateTime>,
    pub ended_at: Option<OffsetDateTime>,
}

impl OAuthGrantRow {
    /// Ends the grant. Its spent refresh tokens go with it, as in the Postgres store (the trigger
    /// of migration 0077).
    pub fn end(&mut self, now: OffsetDateTime) {
        self.ended_at = Some(now);
        self.spent_refresh.clear();
    }
}

pub(crate) struct OAuthCodeRow {
    pub grant_id: Uuid,
    pub code_challenge: String,
    pub redirect_uri: String,
    pub expires_at: OffsetDateTime,
    pub used_at: Option<OffsetDateTime>,
}

/// A one-time sign-in code of an app origin (`app_sign_in_codes`).
pub(crate) struct AppCodeRow {
    pub binding: super::app_sign_in::AppBinding,
    pub user: UserId,
    pub platform_session: Uuid,
    pub state_hash: [u8; 32],
    pub expires_at: OffsetDateTime,
    pub used_at: Option<OffsetDateTime>,
}

/// A session of an app origin (`app_sessions`).
pub(crate) struct AppSessionRow {
    pub session: super::app_sign_in::AppSession,
    pub ended_at: Option<OffsetDateTime>,
}

/// An in-flight identity link flow (`identity_link_flows`, card A-34).
pub(crate) struct IdentityLinkFlowRow {
    pub user: UserId,
    pub session: Uuid,
    pub expires_at: OffsetDateTime,
    pub used_at: Option<OffsetDateTime>,
}

/// All rows of the area.
#[derive(Default)]
pub(crate) struct State {
    pub users: HashMap<UserId, UserRow>,
    pub identities: Vec<Identity>,
    pub sessions: HashMap<Uuid, SessionRow>,
    pub app_passwords: HashMap<AppPasswordId, AppPasswordRow>,
    pub tenants: HashMap<TenantId, Tenant>,
    pub memberships: BTreeMap<(TenantId, UserId), MembershipRow>,
    pub invitations: HashMap<InvitationId, InvitationRow>,
    pub agents: HashMap<AgentId, Agent>,
    pub keys: HashMap<AgentKeyId, KeyRow>,
    pub oauth_clients: HashMap<String, OAuthClient>,
    pub oauth_grants: HashMap<Uuid, OAuthGrantRow>,
    pub oauth_codes: HashMap<[u8; 32], OAuthCodeRow>,
    /// The last known names of people who left a tenant (`principal_names`, decision 0003-5).
    pub principal_names: HashMap<(TenantId, Uuid), String>,
    /// When people left a tenant, the last time ([`crate::tenants::TenantStore::left_at`]).
    pub left_at: HashMap<(TenantId, UserId), OffsetDateTime>,
    /// Sign-in codes of app origins, by tenant and SHA-256 of the code.
    pub app_codes: HashMap<(TenantId, [u8; 32]), AppCodeRow>,
    /// Sessions of app origins, by tenant and SHA-256 of the secret.
    pub app_sessions: HashMap<(TenantId, [u8; 32]), AppSessionRow>,
    /// In-flight identity link flows, by SHA-256 of the state (card A-34).
    pub identity_link_flows: HashMap<[u8; 32], IdentityLinkFlowRow>,
    /// The identities that a person removed (`removed_identities`): user, issuer and subject.
    pub removed_identities: HashSet<(UserId, String, String)>,
    /// The grace periods of version history after a smaller plan (card PLAN-2, T-316).
    pub version_graces: HashMap<TenantId, crate::tenants::VersionGrace>,
    pub order: u64,
}

impl State {
    pub fn next_order(&mut self) -> u64 {
        self.order += 1;
        self.order
    }

    pub fn role_of(&self, t: TenantId, u: UserId) -> Option<MemberRole> {
        self.memberships.get(&(t, u)).map(|m| m.role)
    }

    /// The address that `user` holds now: verified, and an identity of the user still has it as
    /// verified at its provider (as `holds_address!` of the Postgres stores).
    pub fn address_of(&self, user: UserId) -> Option<String> {
        let u = &self.users.get(&user)?.user;
        let held = u.email_verified
            && !u.email.is_empty()
            && !u.email.contains(char::is_whitespace)
            && self.identities.iter().any(|i| {
                i.user_id == user
                    && i.email_verified
                    && i.email.as_deref().is_some_and(|e| same_email(e, &u.email))
            });
        held.then(|| u.email.clone())
    }

    /// Owners, admins and members of a tenant (not guests).
    pub fn member_count(&self, t: TenantId) -> u32 {
        self.memberships
            .iter()
            .filter(|((tt, _), m)| *tt == t && m.role != MemberRole::Guest)
            .count() as u32
    }

    pub fn owner_count(&self, t: TenantId) -> u32 {
        self.memberships
            .iter()
            .filter(|((tt, _), m)| *tt == t && m.role == MemberRole::Owner)
            .count() as u32
    }
}

/// The shared state and dependencies of the in-memory stores of the area.
pub struct MemoryArea {
    pub(crate) state: Mutex<State>,
    pub(crate) deps: MemoryDeps,
    /// Hooks set after construction, for stores that need the tenant store themselves (the
    /// sharing store reads tenant policies, and cleans up when a member leaves).
    late_root: std::sync::OnceLock<Arc<dyn RootCreated>>,
    late_cleanup: std::sync::OnceLock<Arc<dyn MemberCleanup>>,
    /// The app role part of `removeMember` (backlog S-43), set by the apps area; the newest
    /// apps area wins.
    role_cleanup: std::sync::RwLock<Option<Arc<dyn MemberCleanup>>>,
    /// The limit locks of the tenants (card PLAN-2, `tenants::hold`): one async mutex per
    /// tenant, held by an operation that adds to a counted item from its count to its write,
    /// and by a plan change from its counts to its write.
    limit_locks: std::sync::Mutex<HashMap<TenantId, Arc<tokio::sync::Mutex<()>>>>,
}

impl Default for MemoryArea {
    fn default() -> Self {
        Self::new(MemoryDeps::default())
    }
}

impl MemoryArea {
    pub fn new(deps: MemoryDeps) -> Self {
        Self {
            state: Mutex::new(State::default()),
            deps,
            late_root: std::sync::OnceLock::new(),
            late_cleanup: std::sync::OnceLock::new(),
            role_cleanup: std::sync::RwLock::new(None),
            limit_locks: Default::default(),
        }
    }

    /// Takes the limit lock of `tenant` (card PLAN-2): waits for its other holders. Never take
    /// it while holding the state lock.
    pub(crate) async fn hold_limits(&self, tenant: TenantId) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self
            .limit_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(tenant)
            .or_default()
            .clone();
        lock.lock_owned().await
    }

    /// Records a gateway invalidation if configured (card GW-FEED).
    pub(crate) fn record_invalidation(&self, inv: crate::gateway_invalidations::NewInvalidation) {
        if let Some(store) = &self.deps.gateway_invalidations {
            store.record(inv);
        }
    }

    /// Sets the root hook after construction (when `MemoryDeps::root_created` was `None`).
    /// A second call is ignored.
    pub fn set_root_created(&self, hook: Arc<dyn RootCreated>) {
        let _ = self.late_root.set(hook);
    }

    /// Sets the member cleanup after construction (when `MemoryDeps::member_cleanup` was
    /// `None`), for a sharing store that is built with the tenant store. A second call is
    /// ignored.
    pub fn set_member_cleanup(&self, hook: Arc<dyn MemberCleanup>) {
        let _ = self.late_cleanup.set(hook);
    }

    /// Sets the app role cleanup of `removeMember` (backlog S-43). A later call replaces it.
    pub fn set_role_cleanup(&self, hook: Arc<dyn MemberCleanup>) {
        *self.role_cleanup.write().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    pub(crate) fn role_cleanup_hook(&self) -> Option<Arc<dyn MemberCleanup>> {
        self.role_cleanup
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn root_hook(&self) -> Option<&Arc<dyn RootCreated>> {
        self.deps.root_created.as_ref().or(self.late_root.get())
    }

    pub(crate) fn cleanup_hook(&self) -> Option<&Arc<dyn MemberCleanup>> {
        self.deps
            .member_cleanup
            .as_ref()
            .or(self.late_cleanup.get())
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The mailer, for tests that read the sent mails.
    pub fn mailer(&self) -> &Arc<dyn Mailer> {
        &self.deps.mailer
    }

    /// Writes relationship tuples to the engine, if there is one.
    pub(crate) async fn relate(&self, updates: Vec<RelationshipUpdate>) -> Result<()> {
        if updates.is_empty() {
            return Ok(());
        }
        if let Some(a) = &self.deps.authz {
            a.write(updates).await?;
        }
        Ok(())
    }

    /// Writes a whole audit entry (with the client), if there is an audit log.
    pub(crate) async fn record_audit(
        &self,
        ctx: &Context,
        entry: crate::audit::NewAuditEntry,
    ) -> Result<()> {
        if let Some(a) = &self.deps.audit {
            a.record(ctx, entry).await?;
        }
        Ok(())
    }

    /// Writes an audit entry, if there is an audit log.
    pub(crate) async fn audit(
        &self,
        ctx: &Context,
        action: &str,
        target_type: &str,
        target_id: impl ToString,
        data: serde_json::Value,
    ) -> Result<()> {
        if let Some(a) = &self.deps.audit {
            a.record(ctx, audit_entry(action, target_type, target_id, data))
                .await?;
        }
        Ok(())
    }

    /// Checks that `node` is a node of `ctx.tenant` (for scope subtrees).
    ///
    /// A node store that cannot answer (it panics, as the placeholder of an area that is not
    /// built yet does) gives `501 not_implemented`, not a panic of the request.
    pub(crate) async fn check_node(&self, ctx: &Context, node: NodeId) -> Result<()> {
        use futures::FutureExt as _;
        if let Some(n) = &self.deps.nodes {
            let found = std::panic::AssertUnwindSafe(n.ancestors(ctx, node))
                .catch_unwind()
                .await
                .map_err(|_| Error::not_implemented("the scope subtree check (nodes.ancestors)"))?;
            found.map_err(|e| match e {
                Error::Api(_) => Error::not_found("scope subtree"),
                other => other,
            })?;
        }
        Ok(())
    }

    /// Makes a tenant with its root folder and its owner, in the state. Returns the tenant and
    /// the tuples to write.
    pub(crate) fn insert_tenant(
        st: &mut State,
        kind: crate::tenants::TenantKind,
        plan: crate::tenants::Plan,
        name: String,
        owner: UserId,
    ) -> (Tenant, Vec<RelationshipUpdate>) {
        let tenant = Tenant {
            id: TenantId::new(),
            name,
            kind,
            plan,
            region: "hel1".into(),
            root_node_id: NodeId::new(),
            policy: crate::tenants::TenantPolicy::default(),
            created_at: crate::now(),
        };
        st.tenants.insert(tenant.id, tenant.clone());
        let order = st.next_order();
        st.memberships.insert(
            (tenant.id, owner),
            MembershipRow {
                role: MemberRole::Owner,
                content_role: None,
                joined_at: tenant.created_at,
                role_since: tenant.created_at,
                role_lowered_at: None,
                order,
            },
        );
        let tuples = crate::tenants::relations::tenant_created(
            kind,
            tenant.id,
            tenant.root_node_id,
            owner,
            tenant.policy.members_can_share,
        );
        (tenant, tuples)
    }
}

/// One page of `items` (already in order). The cursor is the offset.
pub(crate) fn page_of<T>(items: Vec<T>, page: &PageRequest) -> Result<Page<T>> {
    let offset: usize = match &page.cursor {
        None => 0,
        Some(Cursor(c)) => c.parse().map_err(|_| {
            Error::api(
                crate::error::ErrorCode::BadRequest,
                "the cursor is not valid",
            )
        })?,
    };
    let limit = page.limit() as usize;
    let total = items.len();
    let items: Vec<T> = items.into_iter().skip(offset).take(limit).collect();
    let next = offset + items.len();
    Ok(Page {
        items,
        next_cursor: (next < total).then(|| Cursor(next.to_string())),
    })
}

/// The token issuer of the in-memory services: a [`JwtTokenIssuer`] with a new key for the
/// laptop origin `https://ruum.localhost`.
pub struct MemoryTokenIssuer(pub JwtTokenIssuer);

impl Default for MemoryTokenIssuer {
    fn default() -> Self {
        Self(JwtTokenIssuer::generate(
            "https://ruum.localhost",
            "https://ruum.localhost",
        ))
    }
}

impl std::fmt::Debug for MemoryTokenIssuer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl TokenIssuer for MemoryTokenIssuer {
    fn issuer(&self) -> &str {
        self.0.issuer()
    }
    fn audience(&self) -> &str {
        self.0.audience()
    }
    fn issue(&self, claims: &AccessClaims) -> Result<String> {
        self.0.issue(claims)
    }
    fn verify(&self, token: &str) -> Result<AccessClaims> {
        self.0.verify(token)
    }
    fn verify_for(&self, token: &str, audiences: &[&str]) -> Result<AccessClaims> {
        self.0.verify_for(token, audiences)
    }
    fn signed_by_platform(&self, token: &str) -> bool {
        self.0.signed_by_platform(token)
    }
    fn jwks(&self) -> serde_json::Value {
        self.0.jwks()
    }
    fn seal(&self, purpose: &str, value: &serde_json::Value, seconds: i64) -> Result<String> {
        self.0.seal(purpose, value, seconds)
    }
    fn open(&self, purpose: &str, sealed: &str) -> Result<serde_json::Value> {
        self.0.open(purpose, sealed)
    }
    fn open_late(&self, purpose: &str, sealed: &str, late: i64) -> Result<serde_json::Value> {
        self.0.open_late(purpose, sealed, late)
    }
    fn derive_key(&self, purpose: &str) -> [u8; 32] {
        self.0.derive_key(purpose)
    }
}

/// The in-memory identity store.
#[derive(Clone, Default)]
pub struct MemoryIdentityStore {
    area: Arc<MemoryArea>,
    /// The last bind check of each session ([`IdentityStore::bind_email_grants`]).
    bind_checked: Arc<Mutex<HashMap<Uuid, OffsetDateTime>>>,
    /// Fixed-window rate counters (link start and identity removal, card A-34).
    counters: Arc<crate::mailing::rate::MemoryCounters>,
}

impl MemoryIdentityStore {
    pub fn new(area: Arc<MemoryArea>) -> Self {
        Self {
            area,
            bind_checked: Arc::new(Mutex::new(HashMap::new())),
            counters: Arc::new(crate::mailing::rate::MemoryCounters::default()),
        }
    }

    /// Tells the gateways which app sessions of the platform session `id` ended with it
    /// (`record_sign_out` in Postgres).
    fn app_sessions_ended(&self, id: Uuid, now: OffsetDateTime) {
        let ended: Vec<(TenantId, NodeId, Uuid)> = self
            .area
            .lock()
            .app_sessions
            .values()
            .filter(|row| {
                row.session.platform_session_id == id
                    && row.ended_at.is_none()
                    && row.session.expires_at > now
            })
            .map(|row| &row.session)
            .map(|s| (s.binding.tenant_id, s.binding.app_id, s.id))
            .collect();
        for (tenant, app, session) in ended {
            self.area.record_invalidation(
                crate::gateway_invalidations::NewInvalidation::app_session_ended(
                    tenant, app, session,
                ),
            );
        }
    }

    fn count_identity_change(
        &self,
        user: UserId,
        key: &str,
        limit: i64,
        window_seconds: i64,
    ) -> Result<()> {
        let home = self
            .area
            .lock()
            .users
            .get(&user)
            .map(|r| r.user.home_tenant_id)
            .ok_or_else(not_found_user)?;
        let count = self.counters.hit(home, key, window_seconds);
        if count > limit {
            return Err(crate::mailing::identity_change_rate_limited());
        }
        Ok(())
    }
}

impl MemoryIdentityStore {
    fn new_session(
        &self,
        user: UserId,
        user_agent: Option<String>,
        identity: Option<Uuid>,
    ) -> Result<(Session, String)> {
        let mut st = self.area.lock();
        if !st.users.contains_key(&user) {
            return Err(not_found_user());
        }
        let now = crate::now();
        let secret = secret::random_secret("");
        let session = Session {
            id: Uuid::now_v7(),
            user_id: user,
            created_at: now,
            expires_at: session_expiry(now, now),
            last_seen_at: now,
            user_agent: user_agent.map(|u| u.chars().take(500).collect()),
        };
        st.sessions.insert(
            session.id,
            SessionRow {
                session: session.clone(),
                secret_hash: secret::sha256(&secret),
                ended_at: None,
                identity_id: identity,
            },
        );
        Ok((session, secret))
    }

    /// Sends a notice about an identity to each address at once (no outbox in memory).
    async fn send_notices(
        &self,
        to: Vec<String>,
        render: impl Fn(&str, &str) -> crate::tenants::mail::Mail,
    ) {
        for to in to {
            let mail = render(&to, &self.area.deps.public_url);
            if let Err(e) = self.area.deps.mailer.send(mail).await {
                tracing::warn!(error = %e, "the notice about an identity was not sent");
            }
        }
    }
}

fn not_found_user() -> Error {
    Error::not_found("user")
}

#[async_trait]
impl IdentityStore for MemoryIdentityStore {
    async fn upsert_from_login(&self, login: &VerifiedLogin) -> Result<User> {
        let login = &checked_login(login);
        let now = crate::now();
        // 1. A known identity.
        let known = {
            let mut guard = self.area.lock();
            let st = &mut *guard;
            let known = match st
                .identities
                .iter()
                .find(|i| i.issuer == login.issuer && i.subject == login.subject)
            {
                Some(id) => {
                    let row = st.users.get(&id.user_id).ok_or_else(not_found_user)?;
                    // Only the identity's own row follows the provider: the address of the user
                    // stays (backlog A-33; card MAIL-1, AUTH-1).
                    changed_address(login, id.email.as_deref(), id.email_verified).map_or_else(
                        || Some((row.user.clone(), None)),
                        |email| {
                            let moved = address_moved(id.email.as_deref(), email);
                            Some((row.user.clone(), Some((id.id, email.to_string(), moved))))
                        },
                    )
                }
                None => None,
            };
            // The notice goes to the addresses of until now, so they are read before the change.
            known.map(|(user, changed)| {
                let changed = changed.map(|(identity, email, moved)| {
                    let before: Vec<Identity> = st
                        .identities
                        .iter()
                        .filter(|i| moved && i.user_id == user.id)
                        .cloned()
                        .collect();
                    let to = if moved {
                        notice_addresses(&user, &before)
                    } else {
                        Vec::new()
                    };
                    if let Some(i) = st.identities.iter_mut().find(|i| i.id == identity) {
                        i.email = Some(email);
                        i.email_verified = login.email_verified;
                    }
                    (identity, to)
                });
                (user, changed)
            })
        };
        if let Some((user, changed)) = known {
            if let Some((identity, notices)) = changed {
                self.area
                    .audit(
                        &ctx_of(user.home_tenant_id, user.id),
                        IDENTITY_EMAIL_CHANGED,
                        "identity",
                        identity,
                        serde_json::json!({ "email_verified": login.email_verified }),
                    )
                    .await?;
                let fields = crate::mailing::IdentityEmailChangedFields { changed_at: now };
                self.send_notices(notices, |to, url| fields.render(to, url))
                    .await;
            }
            return Ok(user);
        }
        let identity = Uuid::now_v7();
        let (user, tuples, new_tenant, notices) = {
            let mut st = self.area.lock();
            // Another sign-in of this identity may have come first since the check above.
            if let Some(uid) = st
                .identities
                .iter()
                .find(|i| i.issuer == login.issuer && i.subject == login.subject)
                .map(|i| i.user_id)
            {
                let row = st.users.get(&uid).ok_or_else(not_found_user)?;
                return Ok(row.user.clone());
            }
            let email = login.email.clone().unwrap_or_default();
            // 2. A verified email of a trusted provider links to the user who holds that address
            //    now (design 4.2; the rule of `holds_address!` in Postgres).
            let linked = if login.email_verified && !email.is_empty() {
                st.users
                    .values()
                    .find(|r| {
                        same_email(&r.user.email, &email) && st.address_of(r.user.id).is_some()
                    })
                    .map(|r| r.user.clone())
                    // The person removed this identity: it does not come back by itself.
                    .filter(|u| {
                        let key = (u.id, login.issuer.clone(), login.subject.clone());
                        !st.removed_identities.contains(&key)
                    })
            } else {
                None
            };
            let notices = linked.as_ref().map(|u| {
                let before: Vec<Identity> = st
                    .identities
                    .iter()
                    .filter(|i| i.user_id == u.id)
                    .cloned()
                    .collect();
                notice_addresses(u, &before)
            });
            let (user, tuples, new_tenant) = match linked {
                Some(u) => (u, Vec::new(), None),
                None => {
                    let uid = UserId::new();
                    let display = login
                        .name
                        .clone()
                        .filter(|n| !n.trim().is_empty())
                        .unwrap_or_else(|| default_display_name(&email));
                    let (tenant, tuples) = MemoryArea::insert_tenant(
                        &mut st,
                        crate::tenants::TenantKind::Personal,
                        crate::tenants::Plan::Free,
                        personal_tenant_name(&display),
                        uid,
                    );
                    // Only a verified email is unique: an unverified sign-in keeps the address
                    // but never as verified while a verified user has it.
                    let verified = login.email_verified
                        && !st.users.values().any(|r| {
                            r.user.email_verified && r.user.email.eq_ignore_ascii_case(&email)
                        });
                    let user = User {
                        id: uid,
                        home_tenant_id: tenant.id,
                        email: email.clone(),
                        email_verified: verified,
                        display_name: display,
                        avatar_url: None,
                        created_at: now,
                    };
                    st.users.insert(
                        uid,
                        UserRow {
                            user: user.clone(),
                            preferences: UserPreferences::default(),
                        },
                    );
                    (user, tuples, Some(tenant))
                }
            };
            st.identities.push(Identity {
                id: identity,
                user_id: user.id,
                issuer: login.issuer.clone(),
                subject: login.subject.clone(),
                email: login.email.clone(),
                email_verified: login.email_verified,
                linked_at: now,
            });
            (user, tuples, new_tenant, notices)
        };
        // Never a silent link (card MAIL-1, AUTH-1): an audit entry and a notice to the account.
        if let Some(notices) = notices {
            self.area
                .audit(
                    &ctx_of(user.home_tenant_id, user.id),
                    IDENTITY_LINKED,
                    "identity",
                    identity,
                    serde_json::json!({ "issuer": login.issuer, "by": "verified_email" }),
                )
                .await?;
            let fields = crate::mailing::IdentityLinkedFields {
                account_email: user.email.clone(),
                linked_at: now,
                explicit: false,
            };
            self.send_notices(notices, |to, url| fields.render(to, url))
                .await;
        }
        self.area.relate(tuples).await?;
        if let (Some(t), Some(hook)) = (&new_tenant, self.area.root_hook()) {
            hook.root_created(t, user.id);
        }
        // Email grants and app role email grants to a verified email of a trusted provider bind
        // to the user (through the sharing and app role hooks; backlog S-44). A failure here
        // does not fail the sign-in.
        if user.email_verified
            && login.email_verified
            && login
                .email
                .as_deref()
                .is_some_and(|e| e.eq_ignore_ascii_case(&user.email))
        {
            if let Some(c) = self.area.cleanup_hook()
                && let Err(e) = c.verified_email_signed_in(&user.email, user.id).await
            {
                tracing::warn!(error = %e, user = %user.id, "could not bind email grants");
            }
            if let Some(roles) = self.area.role_cleanup_hook()
                && let Err(e) = roles.verified_email_signed_in(&user.email, user.id).await
            {
                tracing::warn!(error = %e, user = %user.id, "could not bind email app role grants");
            }
        }
        Ok(user)
    }

    async fn get_user(&self, id: UserId) -> Result<User> {
        self.area
            .lock()
            .users
            .get(&id)
            .map(|r| r.user.clone())
            .ok_or_else(not_found_user)
    }

    async fn preferences_of(&self, user: UserId) -> Result<UserPreferences> {
        self.area
            .lock()
            .users
            .get(&user)
            .map(|r| r.preferences.clone())
            .ok_or_else(not_found_user)
    }

    async fn set_locale(&self, user: UserId, locale: Option<String>) -> Result<UserPreferences> {
        let mut st = self.area.lock();
        let row = st.users.get_mut(&user).ok_or_else(not_found_user)?;
        row.preferences.locale = locale;
        Ok(row.preferences.clone())
    }

    async fn find_verified_email(&self, email: &str) -> Result<Option<User>> {
        let st = self.area.lock();
        Ok(st
            .users
            .values()
            .find(|r| same_email(&r.user.email, email) && st.address_of(r.user.id).is_some())
            .map(|r| r.user.clone()))
    }

    async fn identities_of(&self, user: UserId) -> Result<Vec<Identity>> {
        let st = self.area.lock();
        let mut v: Vec<Identity> = st
            .identities
            .iter()
            .filter(|i| i.user_id == user)
            .cloned()
            .collect();
        v.sort_by_key(|i| i.linked_at);
        Ok(v)
    }

    async fn create_session(
        &self,
        user: UserId,
        user_agent: Option<String>,
    ) -> Result<(Session, String)> {
        self.new_session(user, user_agent, None)
    }

    async fn create_session_signed_in(
        &self,
        user: UserId,
        user_agent: Option<String>,
        issuer: &str,
        subject: &str,
    ) -> Result<(Session, String)> {
        let identity = self
            .area
            .lock()
            .identities
            .iter()
            .find(|i| i.user_id == user && i.issuer == issuer && i.subject == subject)
            .map(|i| i.id);
        self.new_session(user, user_agent, identity)
    }

    async fn session_identity(&self, session: Uuid) -> Result<Option<(Identity, OffsetDateTime)>> {
        let now = crate::now();
        let st = self.area.lock();
        let Some(row) = st.sessions.get(&session).filter(|r| r.lives(now)) else {
            return Ok(None);
        };
        Ok(row.identity_id.and_then(|id| {
            st.identities
                .iter()
                .find(|i| i.id == id && i.user_id == row.session.user_id)
                .map(|i| (i.clone(), row.session.created_at))
        }))
    }

    async fn session_created_at(
        &self,
        user: UserId,
        session: Uuid,
    ) -> Result<Option<OffsetDateTime>> {
        let now = crate::now();
        let st = self.area.lock();
        Ok(st
            .sessions
            .get(&session)
            .filter(|r| r.session.user_id == user && r.lives(now))
            .map(|r| r.session.created_at))
    }

    async fn create_identity_link_flow(&self, flow: NewIdentityLinkFlow) -> Result<()> {
        self.count_identity_change(
            flow.user,
            &crate::mailing::identity_link_user_key(flow.user.0),
            crate::mailing::IDENTITY_LINK_PER_USER,
            crate::mailing::IDENTITY_CHANGE_WINDOW_SECONDS,
        )?;
        let now = crate::now();
        let mut st = self.area.lock();
        if !st.users.contains_key(&flow.user) {
            return Err(not_found_user());
        }
        let created_at = st
            .sessions
            .get(&flow.session)
            .filter(|r| r.session.user_id == flow.user && r.lives(now))
            .map(|r| r.session.created_at)
            .ok_or_else(|| unauthenticated("your session has ended", "sign in again"))?;
        if !is_fresh_sign_in(created_at, now) {
            return Err(fresh_sign_in_required());
        }
        st.identity_link_flows
            .retain(|_, r| r.user != flow.user || r.expires_at > now);
        st.identity_link_flows.insert(
            secret::sha256(&flow.state),
            IdentityLinkFlowRow {
                user: flow.user,
                session: flow.session,
                expires_at: now + time::Duration::seconds(flow.ttl_seconds),
                used_at: None,
            },
        );
        Ok(())
    }

    async fn consume_identity_link_flow(
        &self,
        user: UserId,
        session: Uuid,
        state: &str,
    ) -> Result<bool> {
        let now = crate::now();
        let mut st = self.area.lock();
        let session_live = st
            .sessions
            .get(&session)
            .is_some_and(|r| r.session.user_id == user && r.lives(now));
        if !session_live {
            return Ok(false);
        }
        let Some(row) = st.identity_link_flows.get_mut(&secret::sha256(state)) else {
            return Ok(false);
        };
        if row.user != user
            || row.session != session
            || row.used_at.is_some()
            || row.expires_at <= now
        {
            return Ok(false);
        }
        row.used_at = Some(now);
        Ok(true)
    }

    async fn link_identity(
        &self,
        user: UserId,
        session: Uuid,
        login: &VerifiedLogin,
        client: &crate::audit::events::ClientInfo,
    ) -> Result<LinkIdentityOutcome> {
        let login = &checked_login(login);
        let now = crate::now();
        let (user_row, new_identity, recipients) = {
            let mut st = self.area.lock();
            let live = st
                .sessions
                .get(&session)
                .is_some_and(|r| r.session.user_id == user && r.lives(now));
            if !live {
                return Err(unauthenticated("your session has ended", "sign in again"));
            }
            let user_row = st.users.get(&user).ok_or_else(not_found_user)?.user.clone();
            if let Some(existing) = st
                .identities
                .iter()
                .find(|i| i.issuer == login.issuer && i.subject == login.subject)
            {
                if existing.user_id == user {
                    return Ok(LinkIdentityOutcome::AlreadyMine(existing.clone()));
                }
                return Err(identity_belongs_to_another_account());
            }
            let before: Vec<Identity> = st
                .identities
                .iter()
                .filter(|i| i.user_id == user)
                .cloned()
                .collect();
            // Only the addresses from before the link: whoever adds an identity cannot hide it.
            let recipients = notice_addresses(&user_row, &before);
            let identity = Identity {
                id: Uuid::now_v7(),
                user_id: user,
                issuer: login.issuer.clone(),
                subject: login.subject.clone(),
                email: login.email.clone(),
                email_verified: login.email_verified,
                linked_at: now,
            };
            st.identities.push(identity.clone());
            (user_row, identity, recipients)
        };
        let entry = crate::audit::NewAuditEntry::new(IDENTITY_LINKED)
            .target("identity", new_identity.id)
            .client(client.ip.clone(), client.user_agent.clone())
            .data(serde_json::json!({
                "issuer": login.issuer,
                "by": "explicit_link",
                "email_verified": login.email_verified,
            }));
        if let Err(e) = self
            .area
            .record_audit(&ctx_of(user_row.home_tenant_id, user), entry)
            .await
        {
            self.area
                .lock()
                .identities
                .retain(|i| i.id != new_identity.id);
            return Err(e);
        }
        self.area.lock().removed_identities.remove(&(
            user,
            login.issuer.clone(),
            login.subject.clone(),
        ));
        let fields = crate::mailing::IdentityLinkedFields {
            account_email: user_row.email.clone(),
            linked_at: now,
            explicit: true,
        };
        self.send_notices(recipients, |to, url| fields.render(to, url))
            .await;
        Ok(LinkIdentityOutcome::Linked(new_identity))
    }

    async fn remove_identity(
        &self,
        user: UserId,
        session: Uuid,
        identity_id: Uuid,
        client: &crate::audit::events::ClientInfo,
    ) -> Result<()> {
        refuse_old_session(self, user, session).await?;
        self.count_identity_change(
            user,
            &crate::mailing::identity_remove_user_key(user.0),
            crate::mailing::IDENTITY_REMOVE_PER_USER,
            crate::mailing::IDENTITY_CHANGE_WINDOW_SECONDS,
        )?;
        let now = crate::now();
        let removed_key;
        let (user_row, removed, recipients, ended) = {
            let mut st = self.area.lock();
            let (created_at, session_identity) = st
                .sessions
                .get(&session)
                .filter(|r| r.session.user_id == user && r.lives(now))
                .map(|r| (r.session.created_at, r.identity_id))
                .ok_or_else(|| unauthenticated("your session has ended", "sign in again"))?;
            if !is_fresh_sign_in(created_at, now) {
                return Err(fresh_sign_in_required());
            }
            let user_row = st.users.get(&user).ok_or_else(not_found_user)?.user.clone();
            let before: Vec<Identity> = st
                .identities
                .iter()
                .filter(|i| i.user_id == user)
                .cloned()
                .collect();
            let Some(removed) = before.iter().find(|i| i.id == identity_id).cloned() else {
                return Err(Error::not_found("identity"));
            };
            if before.len() <= 1 {
                return Err(last_identity_error());
            }
            let mut others = before.iter().filter(|i| i.id != identity_id);
            if !others.any(|i| works_now(i, session_identity, now)) {
                return Err(other_sign_in_required());
            }
            let recipients = notice_addresses(&user_row, &before);
            let ended: Vec<Uuid> = st
                .sessions
                .iter()
                .filter(|(id, r)| {
                    **id != session
                        && r.session.user_id == user
                        && r.ended_at.is_none()
                        && r.identity_id.is_none_or(|i| i == identity_id)
                })
                .map(|(id, _)| *id)
                .collect();
            for id in &ended {
                if let Some(r) = st.sessions.get_mut(id) {
                    r.ended_at = Some(now);
                }
            }
            // The session that asks goes on, without an identity (`on delete set null`).
            if session_identity == Some(identity_id)
                && let Some(r) = st.sessions.get_mut(&session)
            {
                r.identity_id = None;
            }
            st.identities.retain(|i| i.id != identity_id);
            removed_key = (user, removed.issuer.clone(), removed.subject.clone());
            st.removed_identities.insert(removed_key.clone());
            (user_row, removed, recipients, (session_identity, ended))
        };
        let (session_identity, ended) = ended;
        let entry = crate::audit::NewAuditEntry::new(IDENTITY_REMOVED)
            .target("identity", identity_id)
            .client(client.ip.clone(), client.user_agent.clone())
            .data(serde_json::json!({
                "issuer": removed.issuer,
                "sessions_ended": ended.len(),
            }));
        if let Err(e) = self
            .area
            .record_audit(&ctx_of(user_row.home_tenant_id, user), entry)
            .await
        {
            // No audit entry, no change.
            let mut st = self.area.lock();
            st.identities.push(removed);
            st.removed_identities.remove(&removed_key);
            for id in &ended {
                if let Some(r) = st.sessions.get_mut(id) {
                    r.ended_at = None;
                }
            }
            if let Some(r) = st.sessions.get_mut(&session) {
                r.identity_id = session_identity;
            }
            return Err(e);
        }
        for id in ended {
            self.app_sessions_ended(id, now);
        }
        let fields = crate::mailing::IdentityRemovedFields { removed_at: now };
        self.send_notices(recipients, |to, url| fields.render(to, url))
            .await;
        Ok(())
    }

    async fn session_by_secret(&self, secret_value: &str) -> Result<Session> {
        let hash = secret::sha256(secret_value);
        let now = crate::now();
        let mut st = self.area.lock();
        let row = st
            .sessions
            .values_mut()
            .find(|r| r.secret_hash == hash)
            .filter(|r| r.lives(now))
            .ok_or_else(|| Error::not_found("session"))?;
        // Sliding expiry: a session lives SESSION_DAYS after its last use, and SESSION_MAX_DAYS
        // after its sign-in at most (card MAIL-1, AUTH-6). The row is touched
        // at most every SESSION_TOUCH_SECONDS, so reads do not write on every request.
        if now - row.session.last_seen_at >= time::Duration::seconds(SESSION_TOUCH_SECONDS) {
            row.session.last_seen_at = now;
            row.session.expires_at = session_expiry(row.session.created_at, now);
        }
        Ok(row.session.clone())
    }

    async fn sessions_of(&self, user: UserId) -> Result<Vec<Session>> {
        let now = crate::now();
        let st = self.area.lock();
        let mut v: Vec<Session> = st
            .sessions
            .values()
            .filter(|r| r.session.user_id == user && r.lives(now))
            .map(|r| r.session.clone())
            .collect();
        v.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
        Ok(v)
    }

    async fn end_session(&self, user: UserId, id: Uuid) -> Result<()> {
        let now = crate::now();
        match self.area.lock().sessions.get_mut(&id) {
            Some(r) if r.session.user_id == user && r.ended_at.is_none() => {
                r.ended_at = Some(now);
            }
            _ => return Err(Error::not_found("session")),
        }
        self.app_sessions_ended(id, now);
        Ok(())
    }

    async fn create_app_code(&self, code: super::app_sign_in::NewAppCode) -> Result<String> {
        let now = crate::now();
        let secret = secret::random_secret("");
        let mut st = self.area.lock();
        let live = st
            .sessions
            .get(&code.platform_session)
            .is_some_and(|r| r.session.user_id == code.user && r.lives(now));
        if !live {
            return Err(Error::not_found("session"));
        }
        st.app_codes.retain(|_, r| r.expires_at > now);
        st.app_codes.insert(
            (code.binding.tenant_id, secret::sha256(&secret)),
            AppCodeRow {
                binding: code.binding,
                user: code.user,
                platform_session: code.platform_session,
                state_hash: super::app_sign_in::state_hash(&code.state),
                expires_at: now + time::Duration::seconds(super::app_sign_in::APP_CODE_SECONDS),
                used_at: None,
            },
        );
        Ok(secret)
    }

    async fn redeem_app_code(
        &self,
        binding: &super::app_sign_in::AppBinding,
        code: &str,
        state: &str,
    ) -> Result<Option<(super::app_sign_in::AppSession, String)>> {
        let now = crate::now();
        let mut st = self.area.lock();
        let key = (binding.tenant_id, secret::sha256(code));
        let Some(row) = st.app_codes.get_mut(&key) else {
            return Ok(None);
        };
        // A code is spent by the first try, also a refused one.
        let fresh = row.used_at.is_none() && row.expires_at > now;
        row.used_at = Some(now);
        if !fresh
            || row.binding != *binding
            || !secret::constant_time_eq(&row.state_hash, &super::app_sign_in::state_hash(state))
        {
            return Ok(None);
        }
        let (user, platform_session) = (row.user, row.platform_session);
        let live = st
            .sessions
            .get(&platform_session)
            .is_some_and(|r| r.session.user_id == user && r.lives(now));
        if !live {
            return Ok(None);
        }
        let secret = secret::random_secret("");
        let session = super::app_sign_in::AppSession {
            id: Uuid::now_v7(),
            binding: *binding,
            user_id: user,
            platform_session_id: platform_session,
            created_at: now,
            expires_at: now + time::Duration::hours(super::app_sign_in::APP_SESSION_HOURS),
        };
        st.app_sessions
            .retain(|_, r| r.ended_at.is_none() && r.session.expires_at > now);
        st.app_sessions.insert(
            (binding.tenant_id, secret::sha256(&secret)),
            AppSessionRow {
                session: session.clone(),
                ended_at: None,
            },
        );
        Ok(Some((session, secret)))
    }

    async fn app_session(
        &self,
        tenant: TenantId,
        secret_value: &str,
    ) -> Result<Option<super::app_sign_in::AppSession>> {
        let now = crate::now();
        let st = self.area.lock();
        let Some(row) = st.app_sessions.get(&(tenant, secret::sha256(secret_value))) else {
            return Ok(None);
        };
        if row.ended_at.is_some()
            || row.session.expires_at <= now
            || row.session.binding.tenant_id != tenant
        {
            return Ok(None);
        }
        let live = st
            .sessions
            .get(&row.session.platform_session_id)
            .is_some_and(|r| r.session.user_id == row.session.user_id && r.lives(now));
        Ok(live.then(|| row.session.clone()))
    }

    async fn end_app_session(&self, tenant: TenantId, secret_value: &str) -> Result<()> {
        let ended = {
            let mut st = self.area.lock();
            if let Some(row) = st
                .app_sessions
                .get_mut(&(tenant, secret::sha256(secret_value)))
                && row.ended_at.is_none()
            {
                row.ended_at = Some(crate::now());
                Some((row.session.binding.app_id, row.session.id))
            } else {
                None
            }
        };
        if let Some((app, session)) = ended {
            self.area.record_invalidation(
                crate::gateway_invalidations::NewInvalidation::app_session_ended(
                    tenant, app, session,
                ),
            );
        }
        Ok(())
    }

    async fn bind_email_grants(&self, user: UserId, session: Uuid, force: bool) -> Result<usize> {
        let now = crate::now();
        let email = {
            let st = self.area.lock();
            let live = st
                .sessions
                .values()
                .any(|r| r.session.id == session && r.session.user_id == user && r.lives(now));
            if !live {
                return Ok(0);
            }
            match st.address_of(user) {
                Some(email) => email,
                None => return Ok(0),
            }
        };
        {
            let mut checked = self.bind_checked.lock().unwrap_or_else(|e| e.into_inner());
            let due = force
                || checked
                    .get(&session)
                    .is_none_or(|t| now - *t >= time::Duration::seconds(super::BIND_CHECK_SECONDS));
            if !due {
                return Ok(0);
            }
            checked.insert(session, now);
        }
        let mut total = 0;
        if let Some(c) = self.area.cleanup_hook() {
            total += c.verified_email_signed_in(&email, user).await?;
        }
        if let Some(roles) = self.area.role_cleanup_hook() {
            total += roles.verified_email_signed_in(&email, user).await?;
        }
        Ok(total)
    }

    async fn list_app_passwords(&self, ctx: &Context) -> Result<Vec<AppPassword>> {
        let user = crate::actor::require_user_actor(ctx)?;
        let st = self.area.lock();
        let mut v: Vec<AppPassword> = st
            .app_passwords
            .values()
            .filter(|r| r.user_id == user && r.pw.tenant_id == ctx.tenant)
            .map(|r| r.pw.clone())
            .collect();
        v.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
        Ok(v)
    }

    async fn create_app_password(
        &self,
        ctx: &Context,
        name: String,
        expires_at: Option<OffsetDateTime>,
    ) -> Result<(AppPassword, String)> {
        let user = crate::actor::require_user_actor(ctx)?;
        let name = check_name("the name", &name, 100)?;
        let now = crate::now();
        if expires_at.is_some_and(|e| e <= now) {
            return Err(invalid("expires_at must be in the future"));
        }
        let (pw, secret_value) = {
            let mut st = self.area.lock();
            if st.role_of(ctx.tenant, user).is_none() {
                return Err(Error::not_found("tenant"));
            }
            let secret_value = secret::random_secret(APP_PASSWORD_PREFIX);
            let pw = AppPassword {
                id: AppPasswordId::new(),
                tenant_id: ctx.tenant,
                name,
                prefix: secret::display_prefix(&secret_value, APP_PASSWORD_PREFIX),
                created_at: now,
                expires_at,
                last_used_at: None,
                revoked_at: None,
            };
            st.app_passwords.insert(
                pw.id,
                AppPasswordRow {
                    pw: pw.clone(),
                    user_id: user,
                    secret_hash: secret::sha256(&secret_value),
                    audited_at: None,
                },
            );
            (pw, secret_value)
        };
        self.area
            .audit(
                ctx,
                "auth.app_password_created",
                "app_password",
                pw.id,
                serde_json::json!({ "name": pw.name }),
            )
            .await?;
        Ok((pw, secret_value))
    }

    async fn revoke_app_password(&self, ctx: &Context, id: AppPasswordId) -> Result<()> {
        let user = crate::actor::require_user_actor(ctx)?;
        {
            let mut st = self.area.lock();
            match st.app_passwords.get_mut(&id) {
                Some(r) if r.user_id == user && r.pw.tenant_id == ctx.tenant => {
                    if r.pw.revoked_at.is_none() {
                        r.pw.revoked_at = Some(crate::now());
                    }
                }
                _ => return Err(Error::not_found("app password")),
            }
        }
        self.area
            .audit(
                ctx,
                "auth.app_password_revoked",
                "app_password",
                id,
                serde_json::json!({}),
            )
            .await
    }

    async fn authenticate_app_password_from(
        &self,
        email: &str,
        secret_value: &str,
        client: &crate::audit::events::ClientInfo,
    ) -> Result<Authenticated> {
        let refuse = || {
            unauthenticated(
                "the email or app password is wrong",
                "make a new app password in the web UI",
            )
        };
        if !secret_value.starts_with(APP_PASSWORD_PREFIX) {
            return Err(refuse());
        }
        let hash = secret::sha256(secret_value);
        let now = crate::now();
        let (user_id, tenant_id, id, audit) = {
            let mut st = self.area.lock();
            let (user_id, tenant_id, id) = {
                let r = st
                    .app_passwords
                    .values()
                    .find(|r| secret::constant_time_eq(&r.secret_hash, &hash))
                    .ok_or_else(refuse)?;
                if r.pw.revoked_at.is_some() || r.pw.expires_at.is_some_and(|e| e <= now) {
                    return Err(refuse());
                }
                (r.user_id, r.pw.tenant_id, r.pw.id)
            };
            let user = st.users.get(&user_id).ok_or_else(refuse)?;
            if !user.user.email.eq_ignore_ascii_case(email.trim()) {
                return Err(refuse());
            }
            if st.role_of(tenant_id, user_id).is_none() {
                return Err(refuse());
            }
            let mut audit = false;
            if let Some(r) = st.app_passwords.get_mut(&id) {
                r.pw.last_used_at = Some(now);
                let every =
                    time::Duration::seconds(crate::audit::events::APP_PASSWORD_AUDIT_SECONDS);
                if r.audited_at.is_none_or(|t| now - t >= every) {
                    r.audited_at = Some(now);
                    audit = true;
                }
            }
            (user_id, tenant_id, id, audit)
        };
        if audit {
            self.area
                .record_audit(
                    &ctx_of(tenant_id, user_id),
                    crate::audit::events::app_password_used_entry(id, client),
                )
                .await?;
        }
        Ok(Authenticated {
            actor: Actor::user(user_id),
            bound_tenant: Some(tenant_id),
            scope: None,
            session_id: None,
        })
    }
}

fn ctx_of(tenant: TenantId, user: UserId) -> Context {
    Context {
        tenant,
        actor: Actor::user(user),
        scope: None,
        idempotency_key: None,
    }
}

/// The display name when the identity provider sends none: the part of the email before `@`.
pub fn default_display_name(email: &str) -> String {
    let local = email.split('@').next().unwrap_or_default().trim();
    if local.is_empty() {
        "New user".to_string()
    } else {
        local.chars().take(100).collect()
    }
}

/// The name of a personal tenant: the person's plain name ("Neeme Praks"), with no suffix in any
/// language (the person's decision of 2026-12-04, backlog P-152). The UI shows the kind
/// ("Personal space", "Isiklik ruum") apart. At most 100 characters, the limit of tenant names,
/// without control characters (as `updateTenant` requires of a name).
pub fn personal_tenant_name(display_name: &str) -> String {
    let name: String = display_name
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(100)
        .collect();
    let name = name.trim_end();
    if name.is_empty() {
        "New user".to_string()
    } else {
        name.to_string()
    }
}

/// The name that sign-up gave a personal tenant before backlog P-152: `"<first 80 characters of
/// the display name>'s space"`. Migration `0021_personal_space_names.sql` renames the tenants
/// that still have it; this function is its Rust twin for the tests.
pub fn generated_personal_tenant_name_before_p152(display_name: &str) -> String {
    let base: String = display_name.chars().take(80).collect();
    format!("{base}'s space")
}

/// A fake identity provider for tests: [`MemoryOidcClient::add_login`] registers the login that
/// a code stands for.
#[derive(Debug, Default)]
pub struct MemoryOidcClient {
    logins: Mutex<HashMap<String, VerifiedLogin>>,
}

impl MemoryOidcClient {
    /// The issuer of the fake provider.
    pub const ISSUER: &'static str = "https://idp.ruum.test";

    /// Registers the login that `code` gives at the callback.
    pub fn add_login(&self, code: &str, login: VerifiedLogin) {
        self.logins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(code.to_string(), login);
    }
}

#[async_trait]
impl OidcClient for MemoryOidcClient {
    async fn start_login(
        &self,
        return_to: Option<String>,
        idp_hint: Option<String>,
        language: Option<super::page_language::PageLanguage>,
    ) -> Result<LoginStart> {
        let state = secret::random_secret("");
        let nonce = secret::random_secret("");
        let pkce_verifier = secret::random_secret("");
        let mut url = url::Url::parse(&format!("{}/oauth/v2/authorize", Self::ISSUER))
            .map_err(|e| Error::Internal(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", "ruum-test")
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge", &secret::pkce_challenge(&pkce_verifier))
            .append_pair("code_challenge_method", "S256");
        if let Some(h) = idp_hint {
            url.query_pairs_mut().append_pair("idp_hint", &h);
        }
        if let Some(l) = language {
            url.query_pairs_mut().append_pair("ui_locales", l.tag());
        }
        Ok(LoginStart {
            authorize_url: url.to_string(),
            state,
            nonce,
            pkce_verifier,
            return_to: return_to.unwrap_or_else(|| "/".into()),
        })
    }

    async fn finish_login(&self, code: &str, _start: &LoginStart) -> Result<VerifiedLogin> {
        self.logins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(code)
            .ok_or_else(|| {
                unauthenticated("the sign-in code is not valid", "start the sign-in again")
            })
    }

    async fn logout_url(&self, _id_token_hint: Option<String>) -> Result<String> {
        Ok(format!("{}/oidc/v1/end_session", Self::ISSUER))
    }
}
