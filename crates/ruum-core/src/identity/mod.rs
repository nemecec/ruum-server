//! Identity (`docs/DESIGN.md`, section 4.2): users, linked identities, sessions and sign-in
//! through OIDC. The identity provider is Zitadel; Ruum does not store passwords.
//!
//! Sign-in for the web UI is the OIDC authorization code flow with PKCE, run by the server
//! (`/v1/auth/login` and `/v1/auth/callback`). The server keeps a session and sets an HttpOnly
//! cookie. Native clients and the CLI send a bearer access token. Agents exchange an API key for a
//! short-lived access token that this module signs ([`TokenIssuer`]).
//!
//! Identities are linked only by an explicit action of the signed-in user, or by a verified email
//! from a trusted provider. Never by email alone.
//!
//! Email rules:
//! - `users.email_verified` is true only when a trusted provider verified the email. Only verified
//!   emails are unique among users, so an unverified sign-in never takes an address from its real
//!   owner, and the code never needs to auto-link by email.
//! - An email grant or invitation binds to a user only through its secret invitation token, or
//!   when the user signs in with that email as a verified email of a trusted provider.
//!
//! Authentication of a request (the session cookie, a bearer token) is in [`auth`]; it is used by
//! the `RequestContext` extractor of `ruum-api`, and by the MCP and WebDAV faces.

pub mod app_sign_in;
pub mod auth;
pub mod idempotency;
pub mod memory;
pub mod oidc;
pub mod page_language;
pub mod postgres;
pub mod secret;
pub mod setup;
pub mod sweep;
pub mod tokens;

#[cfg(test)]
pub(crate) mod tests;

use crate::actor::{Actor, Context};
use crate::authz::Scope;
use crate::error::{Error, ErrorCode, Result};
use crate::ids::{AgentId, AppPasswordId, ShareLinkId, TenantId, UserId};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

pub use tokens::{JwtTokenIssuer, issue_user_token};

/// The audience of agent tokens for the app gateway (decision 0006-10): accepted on preview hosts
/// only, never by the REST API.
pub const APPS_AGENT_AUDIENCE: &str = "ruumapps";

/// The name of the session cookie of the web UI.
pub const SESSION_COOKIE: &str = "ruum_session";
/// The name of the CSRF cookie of the web UI (double submit with the `Ruum-Csrf` header). Its
/// value is [`csrf_token`] of the session, so a cookie set by another host (cookie tossing)
/// does not pass the check (decision 0002-3).
pub const CSRF_COOKIE: &str = "ruum_csrf";
/// The name of the CSRF header.
pub const CSRF_HEADER: &str = "ruum-csrf";
/// The CSRF value of a web session: base64url of SHA-256 over a fixed label and the session
/// secret. Only the server and the browser that holds the session cookie know it, so the check
/// compares the `Ruum-Csrf` header with this value, not only with the cookie (decision 0002-3).
/// The label keeps it apart from the stored session hash (`secret::sha256`).
pub fn csrf_token(session_secret: &str) -> String {
    use base64::Engine as _;
    let digest = secret::sha256(&format!("ruum-csrf\0{session_secret}"));
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

/// The name of the single sign-in state cookie of earlier releases. The server no longer sets
/// it; the sign-in routes clear it when a browser still sends it.
pub const LOGIN_COOKIE: &str = "ruum_login";
/// The prefix of the short-lived cookies that hold the state of a sign-in: one cookie per sign-in
/// flow, named by a hash of the flow's `state`, so parallel sign-ins in two tabs do not replace
/// each other's state.
pub const LOGIN_COOKIE_PREFIX: &str = "ruum_login_";
/// How long a sign-in may take: 20 minutes, because a first sign-in also makes an account and
/// waits for a code by email at the identity provider (backlog A-32). A stolen flow cookie is of
/// use for as long, but only together with the `code` of the same flow: that works once, at the
/// identity provider, and only with the PKCE verifier and the nonce of this cookie. The cookie
/// alone signs nobody in, and the callback clears it in the browser at the first use.
pub const LOGIN_SECONDS: i64 = 1200;
/// How long an identity link flow stays valid (card A-34): 10 minutes.
pub const LINK_FLOW_SECONDS: i64 = 600;
/// Adding or removing a sign-in method requires a web session created within this many minutes
/// (design 4.2.1, card A-34).
pub const LINK_SIGN_IN_MINUTES: i64 = 10;
/// How long a web session lives without use.
pub const SESSION_DAYS: i64 = 30;
/// How long a web session lives at most, counted from its sign-in, however often it is used (card
/// MAIL-1, AUTH-6). After it the person signs in again. Provisional: the person confirms it.
pub const SESSION_MAX_DAYS: i64 = 90;

/// When a session that started at `created_at` and is used at `now` ends: [`SESSION_DAYS`] after
/// this use, but never later than [`SESSION_MAX_DAYS`] after its start.
pub fn session_expiry(created_at: OffsetDateTime, now: OffsetDateTime) -> OffsetDateTime {
    (now + time::Duration::days(SESSION_DAYS)).min(session_last_day(created_at))
}

/// The absolute end of a session that started at `created_at`.
pub fn session_last_day(created_at: OffsetDateTime) -> OffsetDateTime {
    created_at + time::Duration::days(SESSION_MAX_DAYS)
}
/// How often a session row records its last use, at most.
pub const SESSION_TOUCH_SECONDS: i64 = 300;
/// The visible prefix of WebDAV app passwords (decision 0001-7).
pub const APP_PASSWORD_PREFIX: &str = "ruum_app_";

/// A person.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct User {
    pub id: UserId,
    /// The personal tenant of the user, made at first sign-in.
    pub home_tenant_id: TenantId,
    pub email: String,
    /// True when a trusted provider verified the email.
    pub email_verified: bool,
    pub display_name: String,
    pub avatar_url: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// The preferences of a user's account (design 12.4). They hold in every tenant, and only the
/// user reads or changes them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserPreferences {
    /// The language of the user interface as a BCP 47 tag, or `None` to follow the browser.
    pub locale: Option<String>,
}

/// The longest language tag that a preference keeps.
pub const LOCALE_MAX_LEN: usize = 35;

/// Whether `tag` is a language tag the preferences accept: a language of 2 or 3 lower-case
/// letters, an optional script (`Latn`) and an optional region (`GB` or `419`). The pattern of
/// `LocaleTag` in the contract.
pub fn valid_locale(tag: &str) -> bool {
    if tag.len() > LOCALE_MAX_LEN {
        return false;
    }
    let mut parts = tag.split('-');
    let lang = parts.next().unwrap_or_default();
    if !(2..=3).contains(&lang.len()) || !lang.bytes().all(|b| b.is_ascii_lowercase()) {
        return false;
    }
    let rest: Vec<&str> = parts.collect();
    let script = |p: &str| {
        p.len() == 4
            && p.as_bytes()[0].is_ascii_uppercase()
            && p.bytes().skip(1).all(|b| b.is_ascii_lowercase())
    };
    let region = |p: &str| {
        (p.len() == 2 && p.bytes().all(|b| b.is_ascii_uppercase()))
            || (p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit()))
    };
    match rest.as_slice() {
        [] => true,
        [a] => script(a) || region(a),
        [a, b] => script(a) && region(b),
        _ => false,
    }
}

/// Checks a new language preference. A tag that is not valid is `validation_failed`.
pub fn check_locale(locale: Option<&str>) -> Result<()> {
    match locale {
        Some(tag) if !valid_locale(tag) => Err(Error::Api(
            crate::error::ApiError::new(
                ErrorCode::ValidationFailed,
                "locale must be a BCP 47 language tag such as en, et or en-GB",
            )
            .with_hint("send a tag such as \"et\", or null to follow the browser"),
        )),
        _ => Ok(()),
    }
}

/// What linking an identity to a signed-in user did (card A-34).
#[derive(Clone, Debug)]
pub enum LinkIdentityOutcome {
    /// A new identity row was added to the user's account.
    Linked(Identity),
    /// This identity already belonged to the same user; nothing changed.
    AlreadyMine(Identity),
}

/// A server-side record of an in-flight identity link, bound to the session that started it
/// (card A-34).
#[derive(Clone, Debug)]
pub struct NewIdentityLinkFlow {
    pub user: UserId,
    pub session: Uuid,
    pub state: String,
    pub ttl_seconds: i64,
}

/// One linked identity of a user at an identity provider.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Identity {
    pub id: Uuid,
    pub user_id: UserId,
    /// The OIDC issuer URL.
    pub issuer: String,
    /// The `sub` claim at the issuer.
    pub subject: String,
    pub email: Option<String>,
    pub email_verified: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub linked_at: OffsetDateTime,
}

/// A web session.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Session {
    pub id: Uuid,
    pub user_id: UserId,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub last_seen_at: OffsetDateTime,
    pub user_agent: Option<String>,
}

/// A WebDAV app password of a user, for one tenant (decision 0001-7). The secret is shown once.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppPassword {
    pub id: AppPasswordId,
    pub tenant_id: TenantId,
    pub name: String,
    /// The first characters of the password, for example `ruum_app_7hQ2`.
    pub prefix: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_used_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub revoked_at: Option<OffsetDateTime>,
}

/// The settings of the OIDC client (Zitadel).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OidcSettings {
    pub issuer: String,
    pub client_id: String,
    /// `None` for a public client (PKCE only), as the `ruum-web` app of the laptop stack.
    pub client_secret: Option<String>,
    pub redirect_uri: String,
    pub scopes: Vec<String>,
    /// The Zitadel IdP ID for a sign-in hint (`google`, `microsoft`). With an ID for the hint,
    /// the authorization request asks Zitadel to go straight to that provider; without one,
    /// Zitadel shows its own choice of providers. Each ID is checked with [`zitadel_idp_id`].
    #[serde(default)]
    pub idp_ids: std::collections::BTreeMap<String, String>,
}

/// Checks a Zitadel resource ID (for example an IdP ID): 1 to 32 ASCII digits. The ID goes into
/// a scope of the authorization request, so nothing else may pass.
pub fn zitadel_idp_id(id: &str) -> Option<&str> {
    let id = id.trim();
    (!id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

/// The start of a login: where to send the browser, and the state to keep until the callback.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LoginStart {
    pub authorize_url: String,
    pub state: String,
    pub nonce: String,
    pub pkce_verifier: String,
    /// The relative path of the web UI to go to after sign-in.
    pub return_to: String,
}

/// The verified claims of an ID token after the callback.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VerifiedLogin {
    pub issuer: String,
    pub subject: String,
    pub email: Option<String>,
    pub email_verified: bool,
    pub name: Option<String>,
    /// The ID token, kept for the end-session request (`id_token_hint`).
    #[serde(default)]
    pub id_token: Option<String>,
}

/// The OIDC client.
#[async_trait]
pub trait OidcClient: Send + Sync {
    /// Builds the authorization URL. `idp_hint` selects Google, Microsoft or passkeys.
    /// `language` asks for the language of the provider's own pages (`ui_locales` of OIDC); a
    /// provider without that language takes another one.
    async fn start_login(
        &self,
        return_to: Option<String>,
        idp_hint: Option<String>,
        language: Option<page_language::PageLanguage>,
    ) -> Result<LoginStart>;
    /// Like [`OidcClient::start_login`], for a person who adds a way to sign in (card A-34): the
    /// provider lets the person choose an account, also when it knows one from an earlier sign-in.
    async fn start_link(
        &self,
        return_to: Option<String>,
        idp_hint: Option<String>,
        language: Option<page_language::PageLanguage>,
    ) -> Result<LoginStart> {
        self.start_login(return_to, idp_hint, language).await
    }
    /// Exchanges the code and verifies the ID token (signature, issuer, audience, nonce).
    async fn finish_login(&self, code: &str, start: &LoginStart) -> Result<VerifiedLogin>;
    /// The end-session URL at the identity provider.
    async fn logout_url(&self, id_token_hint: Option<String>) -> Result<String>;
}

/// The type of a Ruum access token (claim `typ`). The API accepts only these three; tokens for
/// providers (step 2) and apps (step 3) get their own types and audiences.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenType {
    Agent,
    User,
    ShareLink,
}

/// The claims of a Ruum access token (agents, users of native clients, share-link bearers). The
/// claim set is documented in `bearerAuth` of `contracts/openapi.yaml`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AccessClaims {
    pub iss: String,
    /// The audience: the API origin, for example `https://api.ruum.space`. The API refuses a
    /// token whose `aud` is not its own origin.
    pub aud: String,
    /// The token type. The API refuses other types.
    pub typ: TokenType,
    /// The actor: an agent ID, a user ID or a share link ID.
    pub sub: Uuid,
    /// The tenant the token is bound to. Always set for agent and share-link tokens.
    pub tid: Option<TenantId>,
    /// The user for whom the actor acts (agents).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub obo: Option<UserId>,
    /// The agent, when `typ` is `agent`. Its scope is read from the agent row on each request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentId>,
    /// The share link, when `typ` is `share_link`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_link: Option<ShareLinkId>,
    /// The scope of a share-link token: the link's node, role and expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<Scope>,
    pub iat: i64,
    pub exp: i64,
    pub jti: Uuid,
}

impl AccessClaims {
    /// New claims of `typ` for `sub`, valid for `seconds` from now, with the issuer and audience
    /// of `issuer`.
    pub fn new(issuer: &dyn TokenIssuer, typ: TokenType, sub: Uuid, seconds: i64) -> Self {
        let now = crate::now().unix_timestamp();
        Self {
            iss: issuer.issuer().to_string(),
            aud: issuer.audience().to_string(),
            typ,
            sub,
            tid: None,
            obo: None,
            agent: None,
            share_link: None,
            scope: None,
            iat: now,
            exp: now + seconds,
            jti: Uuid::now_v7(),
        }
    }
}

/// The result of an authenticated request: who it is.
#[derive(Clone, Debug)]
pub struct Authenticated {
    pub actor: Actor,
    /// The tenant the credentials are bound to (agent and share-link tokens, app passwords).
    /// `None` for user sessions and user tokens, which choose the tenant per request.
    pub bound_tenant: Option<TenantId>,
    /// The scope of the credentials (agents, share links), as in [`crate::actor::Context`].
    pub scope: Option<Scope>,
    /// The web session of the request, when it came with the session cookie.
    pub session_id: Option<Uuid>,
}

impl Authenticated {
    /// The signed-in user (the actor, or the user an agent acts for). `None` for a share link.
    pub fn user(&self) -> Option<UserId> {
        self.actor.effective_user()
    }
}

/// Signs and verifies Ruum access tokens (asymmetric keys, published as JWKS). The same keys
/// sign short-lived opaque values of the server (the sign-in state, the OAuth consent request),
/// with an audience of their own, so they never pass as access tokens.
pub trait TokenIssuer: Send + Sync {
    /// The `iss` of the tokens.
    fn issuer(&self) -> &str;
    /// The `aud` of access tokens for the API: the API origin.
    fn audience(&self) -> &str;
    fn issue(&self, claims: &AccessClaims) -> Result<String>;
    /// Checks the signature, the issuer and the expiry. The audience must be the API origin or
    /// its `/mcp` URL; the caller compares it with what it needs.
    fn verify(&self, token: &str) -> Result<AccessClaims>;
    /// Checks the signature, the issuer and the expiry like [`TokenIssuer::verify`], with an
    /// audience in `audiences` instead of the API's own (the app gateway takes agent tokens of
    /// [`APPS_AGENT_AUDIENCE`] only; decision 0006-10). The default takes the API audiences only.
    fn verify_for(&self, token: &str, audiences: &[&str]) -> Result<AccessClaims> {
        let claims = self.verify(token)?;
        if audiences
            .iter()
            .any(|a| claims.aud == a.trim_end_matches('/'))
        {
            Ok(claims)
        } else {
            Err(unauthenticated(
                "the access token is for another audience",
                "get a token for this audience",
            ))
        }
    }
    /// Whether `token` carries a valid signature of this issuer's key (any audience, type or
    /// expiry): a credential of the platform. The app gateway refuses such a token when it is
    /// not an agent token for apps, instead of passing it to the app as the app's own scheme.
    fn signed_by_platform(&self, token: &str) -> bool {
        self.verify(token).is_ok()
    }
    /// The public keys as a JWKS document.
    fn jwks(&self) -> serde_json::Value;
    /// Signs a JSON value for `purpose` (for example `oauth_request`), valid for `seconds`.
    fn seal(&self, purpose: &str, value: &serde_json::Value, seconds: i64) -> Result<String>;
    /// Checks a value of [`TokenIssuer::seal`] for `purpose` and returns it.
    fn open(&self, purpose: &str, sealed: &str) -> Result<serde_json::Value>;
    /// The same for a value that may have ended up to `late` seconds ago. It proves only that the
    /// server made the value: use it for text and links, never to let somebody in.
    fn open_late(&self, purpose: &str, sealed: &str, late: i64) -> Result<serde_json::Value>;
    /// A 32-byte secret key for `purpose`, derived from the signing key: the same on every
    /// replica that has the same key. [`TokenIssuer::seal`] signs but does not hide its value;
    /// this key encrypts values the client carries but must not read, such as list cursors
    /// that name rows the caller cannot see ([`crate::paging::seal_cursor`]).
    fn derive_key(&self, purpose: &str) -> [u8; 32];
}

/// Users, identities, sessions and app passwords. Users, identities and sessions are global
/// (decision 0001-3); their `tenant_id` is the user's home tenant.
#[async_trait]
pub trait IdentityStore: Send + Sync {
    /// Finds the user of a login, or makes a new user with a personal tenant. A login whose
    /// identity is unknown links to an existing user only when its email is verified and that
    /// user holds the address now (their account is verified and an identity of theirs still has
    /// the address as verified at its provider, as in `holds_address!`); otherwise it makes a
    /// new user. An address that a verified user row already holds is kept on the new user, but
    /// not as verified.
    ///
    /// A new link to an existing user is never silent (card MAIL-1, AUTH-1; design 4.2.1): it
    /// writes `auth.identity_linked` in the user's home tenant and mails a notice to every
    /// verified address of the account ([`notice_addresses`]), in the transaction of the link. A
    /// known identity whose address changed at the provider gets the new address on its own row,
    /// with `auth.identity_email_changed` and a notice to the verified addresses that the account
    /// had until then; the address of the user (`users.email`) does not move (backlog A-33).
    async fn upsert_from_login(&self, login: &VerifiedLogin) -> Result<User>;
    async fn get_user(&self, id: UserId) -> Result<User>;
    /// The user who holds this verified address now, if any.
    async fn find_verified_email(&self, email: &str) -> Result<Option<User>>;
    async fn identities_of(&self, user: UserId) -> Result<Vec<Identity>>;
    /// The preferences of `user`. An unknown user is `not_found`.
    async fn preferences_of(&self, user: UserId) -> Result<UserPreferences>;
    /// Sets the language preference of `user` (`None` clears it) and returns the preferences.
    /// The caller checks the tag with [`check_locale`]. An unknown user is `not_found`.
    async fn set_locale(&self, user: UserId, locale: Option<String>) -> Result<UserPreferences>;
    /// Starts a web session. Returns it and the secret for the cookie (stored as SHA-256).
    async fn create_session(
        &self,
        user: UserId,
        user_agent: Option<String>,
    ) -> Result<(Session, String)>;
    /// Starts a web session like [`IdentityStore::create_session`] and keeps the identity of the
    /// sign-in that made it: the linked identity of `user` with this `issuer` and `subject`
    /// (card ADMIN-1). An identity that is not linked to `user` is kept as none. The default
    /// keeps no identity.
    async fn create_session_signed_in(
        &self,
        user: UserId,
        user_agent: Option<String>,
        issuer: &str,
        subject: &str,
    ) -> Result<(Session, String)> {
        let _ = (issuer, subject);
        self.create_session(user, user_agent).await
    }
    /// The identity that the live session `session` signed in with, while it is still linked to
    /// the session's user. `None` for an ended or unknown session, or one made without an identity
    /// (by the previous release, or by [`IdentityStore::create_session`]). The platform admin check
    /// reads it (`crate::admin`), with the time of that sign-in (the session's `created_at`). The
    /// default keeps no identity.
    async fn session_identity(&self, session: Uuid) -> Result<Option<(Identity, OffsetDateTime)>> {
        let _ = session;
        Ok(None)
    }
    /// When the live web session `session` of `user` was created, or `None` when it does not
    /// exist, ended, expired, or belongs to another user. Used to require a recent sign-in
    /// ([`LINK_SIGN_IN_MINUTES`]) before linking or removing an identity (card A-34).
    async fn session_created_at(
        &self,
        user: UserId,
        session: Uuid,
    ) -> Result<Option<OffsetDateTime>> {
        let _ = (user, session);
        Ok(None)
    }
    /// Records an in-flight identity link flow for `flow.user` and `flow.session` (card A-34).
    /// Enforces the per-user rate limit, checks that the session is live and created within
    /// [`LINK_SIGN_IN_MINUTES`], and stores only the SHA-256 of `flow.state`.
    async fn create_identity_link_flow(&self, flow: NewIdentityLinkFlow) -> Result<()> {
        let _ = flow;
        Err(Error::Internal(
            "this identity store has no identity link flows".into(),
        ))
    }
    /// Atomically spends a pending identity link flow for `user`, `session`, and `state`.
    /// Returns `Ok(true)` once, only before expiry and while the session lives; any replay,
    /// wrong session, ended session, or unknown state returns `Ok(false)`.
    async fn consume_identity_link_flow(
        &self,
        user: UserId,
        session: Uuid,
        state: &str,
    ) -> Result<bool> {
        let _ = (user, session, state);
        Ok(false)
    }
    /// Links the verified OIDC identity `login` to `user`, requiring that `session` still lives
    /// in the same transaction (card A-34). Never moves an identity owned by another account
    /// (`409 conflict`, hint [`IDENTITY_TAKEN_HINT`]) and never changes `users.email` or
    /// `users.email_verified`. Writes `auth.identity_linked` and queues an email notice.
    async fn link_identity(
        &self,
        user: UserId,
        session: Uuid,
        login: &VerifiedLogin,
        client: &crate::audit::events::ClientInfo,
    ) -> Result<LinkIdentityOutcome> {
        let _ = (user, session, login, client);
        Err(Error::Internal(
            "this identity store does not support linking identities".into(),
        ))
    }
    /// Removes `identity_id` from `user`, requiring a live `session` created within
    /// [`LINK_SIGN_IN_MINUTES`] and another identity that works ([`works_now`]), including under
    /// concurrent requests (card A-34). Enforces the per-user rate limit, ends every other session
    /// that began with this identity or with an unknown one, writes `auth.identity_removed`, and
    /// queues an email notice. A later sign-in with the removed identity never links to `user` by
    /// its verified address; [`IdentityStore::link_identity`] can add it again.
    async fn remove_identity(
        &self,
        user: UserId,
        session: Uuid,
        identity_id: Uuid,
        client: &crate::audit::events::ClientInfo,
    ) -> Result<()> {
        let _ = (user, session, identity_id, client);
        Err(Error::Internal(
            "this identity store does not support removing identities".into(),
        ))
    }
    /// Finds a live session by the secret from the cookie, and marks it as seen.
    async fn session_by_secret(&self, secret: &str) -> Result<Session>;
    /// The live sessions of a user, newest first.
    async fn sessions_of(&self, user: UserId) -> Result<Vec<Session>>;
    /// Ends a session of `user`. A session of another user is `not_found`.
    async fn end_session(&self, user: UserId, id: Uuid) -> Result<()>;
    /// Binds the email grants of the user's verified email in every tenant (decision 0003-2
    /// (b)), for the live web session `session` of the user: only an interactive user session
    /// binds, never an agent token, app password, share-link token or bearer token, so the
    /// caller passes the session of the request (the cookie) or of a new sign-in. Without
    /// `force` it checks at most once per session per [`BIND_CHECK_SECONDS`] (a timestamp on
    /// the session row, shared by every server process); `force` (a sign-in, or the item page
    /// of a share email) skips that throttle. An unverified email binds nothing. A bind makes
    /// the user a guest of a tenant only while the tenant allows guests. Returns the number of
    /// email grants bound. The default binds nothing.
    async fn bind_email_grants(&self, user: UserId, session: Uuid, force: bool) -> Result<usize> {
        let _ = (user, session, force);
        Ok(0)
    }

    /// Issues a one-time sign-in code for an app origin (the platform side of the code flow of
    /// [`app_sign_in`]): bound to the user, the platform session, the app binding and the
    /// gateway's state, valid [`app_sign_in::APP_CODE_SECONDS`]. Returns the code (shown once;
    /// only its SHA-256 is stored).
    async fn create_app_code(&self, code: app_sign_in::NewAppCode) -> Result<String> {
        let _ = code;
        Err(Error::Internal(
            "this identity store has no app sign-in codes".into(),
        ))
    }

    /// Redeems a sign-in code for an app session: at most once, before it expires, only for the
    /// same binding and state, and only while its platform session lives. `None` for any other
    /// case (the caller answers `400` without saying which). Returns the session and the secret
    /// of its cookie (only its SHA-256 is stored).
    async fn redeem_app_code(
        &self,
        binding: &app_sign_in::AppBinding,
        code: &str,
        state: &str,
    ) -> Result<Option<(app_sign_in::AppSession, String)>> {
        let _ = (binding, code, state);
        Ok(None)
    }

    /// The live app session of `secret` in `tenant`: not ended, not expired, and its platform
    /// session still live (signing out of Ruum ends it). `None` otherwise. The caller checks the
    /// binding ([`app_sign_in::AppSession::serves`]).
    async fn app_session(
        &self,
        tenant: TenantId,
        secret: &str,
    ) -> Result<Option<app_sign_in::AppSession>> {
        let _ = (tenant, secret);
        Ok(None)
    }

    /// Ends the app session of `secret` in `tenant` (logout on the app origin). Ending an unknown
    /// or ended session is not an error.
    async fn end_app_session(&self, tenant: TenantId, secret: &str) -> Result<()> {
        let _ = (tenant, secret);
        Ok(())
    }

    /// The app passwords of the caller in `ctx.tenant`, also revoked and expired ones, newest
    /// first. Users only.
    async fn list_app_passwords(&self, ctx: &Context) -> Result<Vec<AppPassword>>;
    /// Makes an app password for the caller in `ctx.tenant` (a member or guest there). Returns
    /// it and the secret. Users only.
    async fn create_app_password(
        &self,
        ctx: &Context,
        name: String,
        expires_at: Option<OffsetDateTime>,
    ) -> Result<(AppPassword, String)>;
    /// Revokes an app password of the caller. Another user's password is `not_found`.
    async fn revoke_app_password(&self, ctx: &Context, id: AppPasswordId) -> Result<()>;
    /// The WebDAV sign-in (HTTP Basic): the user's email and an app password. A system lookup by
    /// the hash; then it checks the email, the expiry and that the user is still a member or
    /// guest of the tenant. The result is the user (actor = the user) bound to that tenant.
    async fn authenticate_app_password(&self, email: &str, secret: &str) -> Result<Authenticated> {
        self.authenticate_app_password_from(
            email,
            secret,
            &crate::audit::events::ClientInfo::default(),
        )
        .await
    }
    /// [`IdentityStore::authenticate_app_password`] for a request from `client`. A successful
    /// sign-in writes `auth.app_password_used` in the password's tenant, at most once per
    /// [`crate::audit::events::APP_PASSWORD_AUDIT_SECONDS`] per password (decision 0003-4). The
    /// check reads the audit table in the same statement that writes, so every server process
    /// shares it.
    async fn authenticate_app_password_from(
        &self,
        email: &str,
        secret: &str,
        client: &crate::audit::events::ClientInfo,
    ) -> Result<Authenticated>;
}

/// The audit action of an identity linked to an existing account (by verified email or explicit
/// link).
pub const IDENTITY_LINKED: &str = "auth.identity_linked";
/// The audit action of a linked identity removed from an account (card A-34).
pub const IDENTITY_REMOVED: &str = "auth.identity_removed";
/// The audit action of a known identity whose address changed at the identity provider.
pub const IDENTITY_EMAIL_CHANGED: &str = "auth.identity_email_changed";

/// Error hint when changing sign-in methods requires a sign-in within [`LINK_SIGN_IN_MINUTES`].
pub const FRESH_SIGN_IN_HINT: &str = "fresh_sign_in_required";
/// Error hint when removing an identity would leave the account with none.
pub const LAST_IDENTITY_HINT: &str = "last_identity";
/// Error hint when nothing shows that another identity of the account still works.
pub const OTHER_SIGN_IN_HINT: &str = "other_sign_in_required";
/// Error hint when linking an identity that already belongs to another account.
pub const IDENTITY_TAKEN_HINT: &str = "identity_already_linked";

/// `403 permission_denied`, hint `fresh_sign_in_required` (card A-34, design 4.2.1).
pub fn fresh_sign_in_required() -> Error {
    Error::Api(
        crate::error::ApiError::new(
            ErrorCode::PermissionDenied,
            "sign in again before changing your ways to sign in",
        )
        .with_hint(FRESH_SIGN_IN_HINT),
    )
}

/// `409 conflict`, hint `last_identity` (card A-34).
pub fn last_identity_error() -> Error {
    Error::Api(
        crate::error::ApiError::new(
            ErrorCode::Conflict,
            "cannot remove your last way to sign in",
        )
        .with_hint(LAST_IDENTITY_HINT),
    )
}

/// `403 permission_denied`, hint `other_sign_in_required` (card A-34).
pub fn other_sign_in_required() -> Error {
    Error::Api(
        crate::error::ApiError::new(
            ErrorCode::PermissionDenied,
            "sign in with another of your ways to sign in before you remove this one",
        )
        .with_hint(OTHER_SIGN_IN_HINT),
    )
}

/// `409 conflict`, hint `identity_already_linked` (card A-34). Never reveals whose account it
/// belongs to.
pub fn identity_belongs_to_another_account() -> Error {
    Error::Api(
        crate::error::ApiError::new(
            ErrorCode::Conflict,
            "this way to sign in is already linked to another account",
        )
        .with_hint(IDENTITY_TAKEN_HINT),
    )
}

/// Whether a session created at `created_at` is fresh enough to add or remove a sign-in method.
pub fn is_fresh_sign_in(created_at: OffsetDateTime, now: OffsetDateTime) -> bool {
    now - created_at <= time::Duration::minutes(LINK_SIGN_IN_MINUTES)
}

/// Refuses a removal from an ended or an old session before the removal is counted, so such a session
/// never uses up the tries of the person (card A-34). The store checks both again under its lock.
async fn refuse_old_session<S: IdentityStore + ?Sized>(
    store: &S,
    user: UserId,
    session: Uuid,
) -> Result<()> {
    let created_at = store
        .session_created_at(user, session)
        .await?
        .ok_or_else(|| unauthenticated("your session has ended", "sign in again"))?;
    if !is_fresh_sign_in(created_at, crate::now()) {
        return Err(fresh_sign_in_required());
    }
    Ok(())
}

/// Whether the last [`LINK_SIGN_IN_MINUTES`] showed that a person can sign in with `identity`: the
/// session that asks (a fresh one, [`is_fresh_sign_in`]) began with it, or it was linked in that
/// time, which takes a sign-in too. An identity whose provider was switched off is still in the
/// account, and Ruum cannot see that. So only a recent sign-in counts as a way that remains.
pub(crate) fn works_now(
    identity: &Identity,
    session_identity: Option<Uuid>,
    now: OffsetDateTime,
) -> bool {
    session_identity == Some(identity.id) || is_fresh_sign_in(identity.linked_at, now)
}

/// Where the notice of a new link or of a changed address goes: the account's verified address and
/// the verified address of each identity that the account had before it, each once. After an address moved to
/// another person, the account's stored address is that person's; the address that the owner's own
/// identity has now still reaches the owner.
pub(crate) fn notice_addresses(user: &User, before: &[Identity]) -> Vec<String> {
    let mut to: Vec<String> = Vec::new();
    let own = user.email_verified.then_some(user.email.as_str());
    let linked = before
        .iter()
        .filter(|i| i.email_verified)
        .filter_map(|i| i.email.as_deref());
    for address in own.into_iter().chain(linked) {
        if !address.is_empty() && !to.iter().any(|t| t.eq_ignore_ascii_case(address)) {
            to.push(address.to_string());
        }
    }
    to
}

/// The address and its state that a login gives a known identity, when they differ from the
/// stored ones. A login without an address changes nothing.
pub(crate) fn changed_address<'a>(
    login: &'a VerifiedLogin,
    stored: Option<&str>,
    stored_verified: bool,
) -> Option<&'a str> {
    let email = login.email.as_deref().filter(|e| !e.is_empty())?;
    (stored != Some(email) || stored_verified != login.email_verified).then_some(email)
}

/// Whether an identity with the address `stored` got another one: then the account hears of it. A
/// change of the case or of `email_verified` alone gets the audit entry only.
pub(crate) fn address_moved(stored: Option<&str>, email: &str) -> bool {
    !stored.is_some_and(|s| s.eq_ignore_ascii_case(email))
}

/// The normal form of an address: trimmed, with the letters A to Z in lower case and every other
/// character as it is. Unicode case rules would make two addresses one: they map the Kelvin sign
/// to `k`, for example. Rights that wait for an address are stored in this form.
pub fn normal_email(email: &str) -> String {
    email.trim().to_ascii_lowercase()
}

/// Whether two addresses are the same one ([`normal_email`]). In SQL: [`email_is`].
pub fn same_email(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// `login` as the stores take it: an address with a blank or a control character in it is never a
/// verified one. ` a@b.c` and `a@b.c` are two addresses to the unique index of `users`, but one
/// where rights wait for an address (card PEOPLE; Kimi PEOPLE-R3-2).
pub(crate) fn checked_login(login: &VerifiedLogin) -> VerifiedLogin {
    let mut login = login.clone();
    let odd = |e: &String| e.chars().any(|c| c.is_whitespace() || c.is_control());
    login.email_verified &= !login.email.as_ref().is_some_and(odd);
    login
}

/// [`same_email`] in SQL, for the column `$col` and the parameter `$param` (trimmed by the
/// caller). The first half uses the indexes on `lower(..)`. `lower` follows Unicode in the
/// databases' collation, so the second half compares with the letters A to Z only.
macro_rules! email_is {
    ($col:literal, $param:literal) => {
        concat!(
            "(lower(",
            $col,
            ") = lower(",
            $param,
            ") and lower(",
            $col,
            " collate \"C\") = lower(",
            $param,
            " collate \"C\"))"
        )
    };
}
pub(crate) use email_is;

/// Whether the user row `$u` holds its address now: the user is verified, and an identity of the
/// user still has the address as verified at its provider. `users.email` stays when the address
/// changes there (backlog A-33), and then it can belong to another person: it decides nothing
/// about rights any more (card PEOPLE). For a system transaction: a tenant does not see the
/// identities of its people.
macro_rules! holds_address {
    ($u:literal) => {
        concat!(
            "(",
            $u,
            ".email_verified and ",
            $u,
            ".email <> '' and ",
            $u,
            ".email !~ '\\s' and exists (select 1 from identities i where i.user_id = ",
            $u,
            ".id and i.email_verified and lower(i.email collate \"C\") = lower(",
            $u,
            ".email collate \"C\")))"
        )
    };
}
pub(crate) use holds_address;

/// A web session checks for email grants to bind at most once in this many seconds
/// ([`IdentityStore::bind_email_grants`] without `force`).
pub const BIND_CHECK_SECONDS: i64 = 60;

/// The `unauthenticated` error with a hint.
pub fn unauthenticated(message: &str, hint: &str) -> Error {
    Error::Api(crate::error::ApiError::new(ErrorCode::Unauthenticated, message).with_hint(hint))
}

/// An audit entry of this area with a target. The one place where this area builds a
/// [`crate::audit::NewAuditEntry`], so a new field of the entry (for example the client IP and
/// user agent of the journal area) is set here only.
pub(crate) fn audit_entry(
    action: &str,
    target_type: &str,
    target_id: impl ToString,
    data: serde_json::Value,
) -> crate::audit::NewAuditEntry {
    crate::audit::NewAuditEntry {
        action: action.to_string(),
        target_type: Some(target_type.to_string()),
        target_id: Some(target_id.to_string()),
        ip: None,
        user_agent: None,
        data,
    }
}

/// The `validation_failed` error.
pub fn invalid(message: impl Into<String>) -> Error {
    Error::api(ErrorCode::ValidationFailed, message)
}

/// Checks a display name, tenant name or agent name: 1 to `max` characters after trimming.
pub fn check_name(what: &str, name: &str, max: usize) -> Result<String> {
    let name = name.trim();
    let n = name.chars().count();
    if n == 0 || n > max {
        return Err(invalid(format!("{what} must have 1 to {max} characters")));
    }
    if name.chars().any(|c| c.is_control()) {
        return Err(invalid(format!("{what} must not hold control characters")));
    }
    Ok(name.to_string())
}

/// A light check of an email address: one `@`, a dot in the domain, no spaces. The address is
/// stored as given (trimmed); comparisons ignore case.
pub fn check_email(email: &str) -> Result<String> {
    let e = email.trim();
    let ok = e.len() <= 320
        && !e.chars().any(char::is_whitespace)
        && e.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && domain.contains('.') && !domain.contains('@')
        });
    if ok {
        Ok(e.to_string())
    } else {
        Err(invalid("not a valid email address"))
    }
}
