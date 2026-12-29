//! The checks of the tokens at `ruum.internal` (card R-3, decision 0006-10): workload tokens,
//! the gateway's user tokens (`Ruum-User`) and delegated tokens. Both the runtime API
//! (`ruum-runtime-api`, its `token` module re-exports this one) and the core's internal routes
//! for the runtime API use them: the core checks every token again and takes the caller only
//! from a token that passes (review of R-3, required change 1).
//!
//! Every check verifies the EdDSA signature with the key that the header's `kid` names in its
//! own key set (a token without `kid`, or with a `kid` of another set, is refused), then `typ`,
//! `aud`, `iss`, `exp` (no grace), `iat` and `nbf` (at most [`SKEW_SECONDS`] in the future),
//! the longest life of its kind, and the required claims. A refusal names the claim, never a
//! value. Credentials never mix: each kind has its own `typ`, so a token of one kind never
//! passes the check of another (a workload token as a delegated token, a user token as a
//! workload token, an API token of the REST API as either).
//!
//! Delegated tokens are signed by the core with the workload-token key
//! (`delegated-token.schema.json`: "EdDSA, the workload-token keys";
//! [`crate::apps::workload_tokens::WorkloadTokenIssuer::sign_delegated`]), so the runtime API
//! holds no signing key at all and checks both kinds with the one public key set.
//!
//! Both kinds carry `dep`, the deployment the token was made for (an extra claim; for a preview
//! it is `sub`). The core serves a live token only while `dep` is the app's live deployment, so
//! an instance of a replaced live deployment stops working when the new one is published.

use crate::apps::workload_tokens::{BINDING_TYP, DELEGATED_TYP, INTERNAL_AUDIENCE, WORKLOAD_TYP};
use crate::identity::app_sign_in::AppEnv;
use crate::ids::{NodeId, TenantId};
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

/// How far in the future `iat` and `nbf` may be (clock skew), in seconds.
pub const SKEW_SECONDS: i64 = 60;
/// The longest life of a delegated token (`exp - iat`), in seconds (the contract: 5 minutes).
pub const DELEGATED_SECONDS: i64 = 300;
/// The longest life of a user token (`exp - iat`), in seconds (the contract: 60).
pub const USER_TOKEN_SECONDS: i64 = 60;
/// The longest life of a short-lived app-to-app API binding token (`exp - iat`), in seconds
/// (card B-3b: 60 seconds, never a long-lived secret).
pub const BINDING_TOKEN_SECONDS: i64 = 60;
/// The longest delegation chain allowed across app-to-app calls (design 9.10;
/// `contracts/apps/user-token.schema.json` `chain.maxItems: 3`).
pub const MAX_DELEGATION_HOPS: usize = 3;
/// `typ` of a user token.
pub const USER_TYP: &str = "app_user";
/// The longest token that is read at all.
pub const MAX_TOKEN_BYTES: usize = 8192;

/// Why a token is refused (claim names only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenError(pub String);

impl std::fmt::Display for TokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn bad(what: impl Into<String>) -> TokenError {
    TokenError(what.into())
}

fn now() -> i64 {
    crate::now().unix_timestamp()
}

/// A public key set: EdDSA keys by `kid`.
#[derive(Clone)]
pub struct KeySet {
    keys: Vec<(String, DecodingKey)>,
    /// The keys as JSON Web Keys, public members only.
    public: Vec<Value>,
}

impl std::fmt::Debug for KeySet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kids: Vec<&str> = self.keys.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("KeySet").field("kids", &kids).finish()
    }
}

impl KeySet {
    /// The keys of a JWKS value. Keys without a `kid` or that are not Ed25519 are left out.
    /// A set with a private member (`d`) is refused whole: it is a wrong file, and nobody must
    /// go on with it unnoticed (Kimi review of APP-KEYS, finding 3).
    pub fn from_jwks(v: &Value) -> Result<Self, String> {
        let private = |k: &Value| k.get("d").is_some();
        if v.get("keys")
            .and_then(Value::as_array)
            .is_some_and(|keys| keys.iter().any(private))
        {
            return Err("a key of the set has a private member".into());
        }
        let set: JwkSet =
            serde_json::from_value(v.clone()).map_err(|_| "not a JSON Web Key Set".to_string())?;
        let (mut keys, mut public) = (Vec::new(), Vec::new());
        for k in &set.keys {
            let Some(kid) = k.common.key_id.clone() else {
                continue;
            };
            if let Ok(d) = DecodingKey::from_jwk(k) {
                keys.push((kid, d));
                public.extend(serde_json::to_value(k));
            }
        }
        if keys.is_empty() {
            return Err("the key set has no usable key".into());
        }
        Ok(Self { keys, public })
    }

    /// The set as a JSON Web Key Set (public members only: the type of a parsed key has no
    /// private one).
    pub fn jwks(&self) -> Value {
        serde_json::json!({ "keys": self.public })
    }

    /// The keys of a JWKS file.
    pub fn from_file(path: &std::path::Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {}", path.display(), e.kind()))?;
        Self::from_text(&text, path)
    }

    /// The keys of the text of a JWKS file at `path` (named in the errors only).
    pub fn from_text(text: &str, path: &std::path::Path) -> Result<Self, String> {
        let v: Value =
            serde_json::from_str(text).map_err(|_| format!("{} is not JSON", path.display()))?;
        Self::from_jwks(&v).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The `kid` of each key, in the set's order (public values; for logs).
    pub fn kids(&self) -> Vec<String> {
        self.keys.iter().map(|(k, _)| k.clone()).collect()
    }

    /// The claims of `token` when its EdDSA signature verifies with the key its `kid` names.
    /// No claim is checked here.
    pub fn verify(&self, token: &str) -> Result<Value, TokenError> {
        if token.len() > MAX_TOKEN_BYTES {
            return Err(bad("the token is too long"));
        }
        let header = jsonwebtoken::decode_header(token).map_err(|_| bad("not a JWT"))?;
        if header.alg != Algorithm::EdDSA {
            return Err(bad("alg is not EdDSA"));
        }
        let kid = header.kid.ok_or_else(|| bad("the token has no kid"))?;
        let key = self
            .keys
            .iter()
            .find(|(k, _)| *k == kid)
            .map(|(_, d)| d)
            .ok_or_else(|| bad("no key of the key set has the token's kid"))?;
        let mut v = Validation::new(Algorithm::EdDSA);
        v.required_spec_claims.clear();
        v.validate_exp = false;
        v.validate_nbf = false;
        v.validate_aud = false;
        jsonwebtoken::decode::<Value>(token, key, &v)
            .map(|d| d.claims)
            .map_err(|_| bad("the signature does not verify"))
    }
}

/// The `typ` claim of a token, without any check (to pick the checker; never trusted). A token
/// over [`MAX_TOKEN_BYTES`] has none.
pub fn peek_typ(token: &str) -> Option<String> {
    use base64::Engine as _;
    if token.len() > MAX_TOKEN_BYTES {
        return None;
    }
    let part = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(part.trim_end_matches('='))
        .ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    v.get("typ").and_then(Value::as_str).map(str::to_string)
}

fn string<'a>(c: &'a Value, k: &str) -> Result<&'a str, TokenError> {
    c.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad(format!("{k} is missing")))
}

fn uuid(c: &Value, k: &str) -> Result<Uuid, TokenError> {
    Uuid::parse_str(string(c, k)?).map_err(|_| bad(format!("{k} is not a UUID")))
}

fn env(c: &Value) -> Result<AppEnv, TokenError> {
    AppEnv::parse(string(c, "env")?).ok_or_else(|| bad("env is not live or preview"))
}

/// The common claim checks: `typ`, `iss`, numeric `iat` and `exp`, `exp` after now, `iat` and
/// `nbf` not beyond the skew, `exp - iat` between 1 and `max_life`, a `jti`.
fn times_and_kind(
    c: &Value,
    typ: &str,
    issuer: &str,
    max_life: i64,
) -> Result<(i64, i64), TokenError> {
    let (iat, exp) = times_and_kind_ever(c, typ, issuer, max_life)?;
    if exp <= now() {
        return Err(bad("exp has passed"));
    }
    Ok((iat, exp))
}

/// [`times_and_kind`] of a token that may have ended.
fn times_and_kind_ever(
    c: &Value,
    typ: &str,
    issuer: &str,
    max_life: i64,
) -> Result<(i64, i64), TokenError> {
    if c.get("typ").and_then(Value::as_str) != Some(typ) {
        return Err(bad(format!("typ is not {typ}")));
    }
    if c.get("iss").and_then(Value::as_str) != Some(issuer) {
        return Err(bad("iss is not this instance"));
    }
    let (Some(iat), Some(exp)) = (
        c.get("iat").and_then(Value::as_i64),
        c.get("exp").and_then(Value::as_i64),
    ) else {
        return Err(bad("iat and exp must both be numbers"));
    };
    let t = now();
    if iat > t + SKEW_SECONDS {
        return Err(bad("iat is in the future"));
    }
    match c.get("nbf") {
        None => {}
        Some(n) => match n.as_i64() {
            Some(n) if n <= t + SKEW_SECONDS => {}
            Some(_) => return Err(bad("nbf is in the future")),
            None => return Err(bad("nbf is not a number")),
        },
    }
    if exp <= iat || exp - iat > max_life {
        return Err(bad(format!(
            "exp - iat must be between 1 and {max_life} seconds"
        )));
    }
    string(c, "jti")?;
    Ok((iat, exp))
}

/// A verified workload token: the calling principal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workload {
    pub tenant: TenantId,
    pub app: NodeId,
    /// The app node ID (live) or the deployment ID (preview).
    pub principal: Uuid,
    /// The deployment the token was made for (`dep`; a preview's is its principal).
    pub deployment: Uuid,
    pub environment: AppEnv,
}

/// The principal claims of a workload or delegated token: `tid`, `app`, `sub`, `dep`, `env`.
/// A live principal is its app; a preview principal is its deployment (`dep == sub`).
fn principal_claims(c: &Value) -> Result<Workload, TokenError> {
    let w = Workload {
        tenant: TenantId(uuid(c, "tid")?),
        app: NodeId(uuid(c, "app")?),
        principal: uuid(c, "sub")?,
        deployment: uuid(c, "dep")?,
        environment: env(c)?,
    };
    match w.environment {
        AppEnv::Live if w.principal != w.app.0 => Err(bad("the live principal is not its app")),
        AppEnv::Preview if w.principal == w.app.0 => {
            Err(bad("a preview principal is its deployment"))
        }
        AppEnv::Preview if w.deployment != w.principal => {
            Err(bad("dep of a preview is not its principal"))
        }
        _ => Ok(w),
    }
}

/// Checks a workload token (see the module docs).
pub fn verify_workload(token: &str, keys: &KeySet, issuer: &str) -> Result<Workload, TokenError> {
    let c = keys.verify(token)?;
    if c.get("aud").and_then(Value::as_str) != Some(INTERNAL_AUDIENCE) {
        return Err(bad("aud is not ruum.internal"));
    }
    times_and_kind(
        &c,
        WORKLOAD_TYP,
        issuer,
        crate::apps::workload_tokens::WORKLOAD_TOKEN_LIFETIME.as_secs() as i64,
    )?;
    principal_claims(&c)
}

/// Whether `s` is a valid delegation chain entry (`app:<canonical-uuid>`, `user-token.schema.json`).
pub fn valid_chain_entry(s: &str) -> bool {
    s.strip_prefix("app:")
        .is_some_and(|id| Uuid::parse_str(id).is_ok_and(|u| u.hyphenated().to_string() == id))
}

/// Parses an optional `chain` claim: must be an array of at most [`MAX_DELEGATION_HOPS`] valid
/// `app:<uuid>` entries.
fn parse_chain(c: &Value) -> Result<Vec<String>, TokenError> {
    let Some(raw) = c.get("chain") else {
        return Ok(Vec::new());
    };
    if raw.is_null() {
        return Ok(Vec::new());
    }
    let arr = raw
        .as_array()
        .ok_or_else(|| bad("chain must be an array"))?;
    if arr.len() > MAX_DELEGATION_HOPS {
        return Err(bad("chain exceeds maximum delegation hops"));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| bad("chain entry must be a string"))?;
        if !valid_chain_entry(s) {
            return Err(bad("chain entry is not app:<uuid>"));
        }
        out.push(s.to_string());
    }
    Ok(out)
}

/// A verified user token (`contracts/apps/user-token.schema.json`), as the exchange needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserToken {
    pub aud: String,
    pub env: String,
    pub sub: String,
    /// The tenant slug.
    pub tenant: String,
    pub actor: String,
    pub on_behalf_of: Option<String>,
    /// The delegation chain carried by an `actor: app` token (oldest first, at most 3).
    pub chain: Vec<String>,
    pub jti: String,
    pub exp: i64,
}

/// Checks a user token against the gateway's key set: signature, `typ` `app_user`, `iss`,
/// `exp`, at most [`USER_TOKEN_SECONDS`] long, and the claims the exchange reads. `aud`, `env`
/// and `tenant` are compared with the caller by the exchange.
pub fn verify_user(token: &str, keys: &KeySet, issuer: &str) -> Result<UserToken, TokenError> {
    let c = keys.verify(token)?;
    let (_, exp) = times_and_kind(&c, USER_TYP, issuer, USER_TOKEN_SECONDS)?;
    let chain = parse_chain(&c)?;
    Ok(UserToken {
        aud: string(&c, "aud")?.to_string(),
        env: string(&c, "env")?.to_string(),
        sub: string(&c, "sub")?.to_string(),
        tenant: string(&c, "tenant")?.to_string(),
        actor: string(&c, "actor")?.to_string(),
        on_behalf_of: c
            .get("on_behalf_of")
            .and_then(Value::as_str)
            .map(str::to_string),
        chain,
        jti: string(&c, "jti")?.to_string(),
        exp,
    })
}

/// The audience a user token must have for this caller: `app:<app>` live,
/// `app:<app>/preview/<deployment>` for a preview.
pub fn expected_audience(app: NodeId, environment: AppEnv, principal: Uuid) -> String {
    match environment {
        AppEnv::Live => format!("app:{}", app.0),
        AppEnv::Preview => format!("app:{}/preview/{principal}", app.0),
    }
}

/// A verified delegated token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delegated {
    pub caller: Workload,
    pub bindings: Vec<String>,
    /// The sealed user (`on_behalf_of`).
    pub user: Uuid,
    /// The sealed agent (`agent`).
    pub agent: Option<Uuid>,
    /// Apps already in the delegation chain before this caller (oldest first, at most 3).
    pub chain: Vec<String>,
    /// The sandbox instance the token is bound to (`ins`, card RT-GATE): the runtime API takes
    /// it only from that instance's address. `None` for a token made before the binding.
    pub instance: Option<Uuid>,
}

/// The claims of a delegated token (`contracts/apps/delegated-token.schema.json`; `app`, the
/// app node of a preview principal, and `dep`, the deployment, are extra claims).
#[derive(Clone, Debug, Serialize)]
pub struct DelegatedClaims {
    pub iss: String,
    pub aud: String,
    pub typ: String,
    pub sub: Uuid,
    pub tid: TenantId,
    pub app: NodeId,
    pub dep: Uuid,
    pub env: String,
    pub act: Value,
    pub on_behalf_of: Uuid,
    pub agent: Option<Uuid>,
    pub chain: Vec<String>,
    pub bindings: Vec<String>,
    /// The sandbox instance that exchanged the token (card RT-GATE).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ins: Option<Uuid>,
    pub iat: i64,
    pub exp: i64,
    pub jti: String,
}

impl DelegatedClaims {
    /// The claims of a new delegated token of `caller` acting for the sealed `user` through
    /// `bindings`, valid for [`DELEGATED_SECONDS`] from now.
    pub fn new(
        issuer: &str,
        caller: &Workload,
        bindings: Vec<String>,
        user: Uuid,
        agent: Option<Uuid>,
    ) -> Self {
        let t = now();
        Self {
            iss: issuer.trim_end_matches('/').to_string(),
            aud: INTERNAL_AUDIENCE.into(),
            typ: DELEGATED_TYP.into(),
            sub: caller.principal,
            tid: caller.tenant,
            app: caller.app,
            dep: caller.deployment,
            env: caller.environment.as_str().into(),
            act: json!({ "kind": "app", "id": caller.principal }),
            on_behalf_of: user,
            agent,
            chain: Vec::new(),
            bindings,
            ins: None,
            iat: t,
            exp: t + DELEGATED_SECONDS,
            jti: Uuid::now_v7().to_string(),
        }
    }

    /// Sets the delegation chain carried by this delegated token.
    pub fn with_chain(mut self, chain: Vec<String>) -> Self {
        self.chain = chain;
        self
    }
}

/// A verified short-lived app-to-app API binding token (`typ: app_binding`, card B-3b).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindingToken {
    pub caller: Workload,
    pub target_app: NodeId,
    pub binding_id: Uuid,
    pub api: String,
    pub scopes: Vec<String>,
    /// Sealed user UUID when delegated.
    pub user: Option<Uuid>,
    /// Sealed agent UUID when delegated through an agent.
    pub agent: Option<Uuid>,
    /// Delegation chain (oldest first, at most [`MAX_DELEGATION_HOPS`]).
    pub chain: Vec<String>,
    pub exp: i64,
    pub jti: String,
}

/// Claims of a short-lived app-to-app API binding token (`typ: app_binding`, card B-3b).
#[derive(Clone, Debug, Serialize)]
pub struct BindingTokenClaims {
    pub iss: String,
    pub aud: String,
    pub typ: String,
    pub sub: Uuid,
    pub tid: TenantId,
    pub app: NodeId,
    pub dep: Uuid,
    pub env: String,
    pub bid: Uuid,
    pub api: String,
    pub scopes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chain: Vec<String>,
    pub iat: i64,
    pub nbf: i64,
    pub exp: i64,
    pub jti: String,
}

impl BindingTokenClaims {
    /// Builds claims for a short-lived binding token valid for [`BINDING_TOKEN_SECONDS`] (60 s).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        issuer: &str,
        caller: &Workload,
        target_app: NodeId,
        binding_id: Uuid,
        api: String,
        scopes: Vec<String>,
        user: Option<Uuid>,
        agent: Option<Uuid>,
        chain: Vec<String>,
    ) -> Self {
        let t = now();
        Self {
            iss: issuer.trim_end_matches('/').to_string(),
            aud: format!("app:{}", target_app.0),
            typ: BINDING_TYP.into(),
            sub: caller.principal,
            tid: caller.tenant,
            app: caller.app,
            dep: caller.deployment,
            env: caller.environment.as_str().into(),
            bid: binding_id,
            api,
            scopes,
            on_behalf_of: user,
            agent,
            chain,
            iat: t,
            nbf: t,
            exp: t + BINDING_TOKEN_SECONDS,
            jti: Uuid::now_v7().to_string(),
        }
    }
}

/// Checks a short-lived app-to-app API binding token (`typ: app_binding`, card B-3b).
pub fn verify_binding_token(
    token: &str,
    keys: &KeySet,
    issuer: &str,
) -> Result<BindingToken, TokenError> {
    let c = keys.verify(token)?;
    let (_, exp) = times_and_kind(&c, BINDING_TYP, issuer, BINDING_TOKEN_SECONDS)?;
    binding_token(&c, exp)
}

/// [`verify_binding_token`] for a call that began while the token was good and is still open (card
/// LR-3): the same checks, but the token may have ended since. The token is good for beginning a
/// call; the caller of this function checks the right itself again. Never for a new call.
pub fn verify_binding_token_of_open_call(
    token: &str,
    keys: &KeySet,
    issuer: &str,
) -> Result<BindingToken, TokenError> {
    let c = keys.verify(token)?;
    let (_, exp) = times_and_kind_ever(&c, BINDING_TYP, issuer, BINDING_TOKEN_SECONDS)?;
    binding_token(&c, exp)
}

fn binding_token(c: &Value, exp: i64) -> Result<BindingToken, TokenError> {
    let aud = string(c, "aud")?;
    let target_app = aud
        .strip_prefix("app:")
        .and_then(|s| {
            Uuid::parse_str(s)
                .ok()
                .filter(|u| u.hyphenated().to_string() == s)
        })
        .map(NodeId)
        .ok_or_else(|| bad("aud is not app:<uuid>"))?;
    let caller = principal_claims(c)?;
    let binding_id = uuid(c, "bid")?;
    let api = string(c, "api")?.to_string();
    if !valid_binding_name(&api) {
        return Err(bad("api is not a valid API name"));
    }
    let raw_scopes = c
        .get("scopes")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("scopes is missing"))?;
    if raw_scopes.is_empty() || raw_scopes.len() > 50 {
        return Err(bad("scopes must have 1 to 50 items"));
    }
    let mut scopes = Vec::with_capacity(raw_scopes.len());
    for s in raw_scopes {
        let s = s
            .as_str()
            .filter(|v| crate::apps::apis::valid_scope_name(v))
            .ok_or_else(|| bad("scopes holds an invalid scope"))?;
        scopes.push(s.to_string());
    }
    let user = match c.get("on_behalf_of") {
        None | Some(Value::Null) => None,
        Some(_) => Some(uuid(c, "on_behalf_of")?),
    };
    let agent = match c.get("agent") {
        None | Some(Value::Null) => None,
        Some(_) => Some(uuid(c, "agent")?),
    };
    if agent.is_some() && user.is_none() {
        return Err(bad("agent requires on_behalf_of"));
    }
    let chain = parse_chain(c)?;
    if !chain.is_empty() && user.is_none() {
        return Err(bad("chain requires on_behalf_of"));
    }
    Ok(BindingToken {
        caller,
        target_app,
        binding_id,
        api,
        scopes,
        user,
        agent,
        chain,
        exp,
        jti: string(c, "jti")?.to_string(),
    })
}

/// The longest life of a call ticket (`exp - iat`), in seconds (card G-3c). It covers the
/// caller's body, the internal gateway's total deadline of the call and the way back to the
/// core; the runtime API keeps its deadline well below it.
pub const CALL_TICKET_SECONDS: i64 = 120;

/// How long the core keeps the claim of a used call ticket (card G-3d, backlog T-267 item 1):
/// a little longer than the ticket lives, not the 24 hours of other idempotency keys. The
/// ticket's `exp` refuses every later use; the extra time covers clock differences between
/// the core processes and the database (three times [`SKEW_SECONDS`]).
pub const CALL_TICKET_CLAIM_SECONDS: i64 = CALL_TICKET_SECONDS + 3 * SKEW_SECONDS;

/// The claims of the ticket of one internal gateway call (card G-3c). The core signs what it
/// decided when it allowed the call; the runtime API sends the ticket back with the call's
/// final status, so the called app's telemetry row holds only values the core decided (the
/// runtime API adds the status alone).
#[derive(Clone, Debug, Serialize)]
pub struct CallTicketClaims {
    pub iss: String,
    pub aud: String,
    pub typ: String,
    /// The calling principal and its app, deployment, tenant and environment.
    pub sub: Uuid,
    pub tid: TenantId,
    pub app: NodeId,
    pub dep: Uuid,
    pub env: String,
    /// The called app and its live deployment.
    pub target: NodeId,
    pub tdep: Uuid,
    pub api: String,
    pub scopes: Vec<String>,
    /// The pairwise subject of the user for the called app, when delegated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chain: Vec<String>,
    pub iat: i64,
    pub nbf: i64,
    pub exp: i64,
    /// The call's ID (a UUIDv7): one telemetry row per ID.
    pub jti: Uuid,
}

impl CallTicketClaims {
    /// The ticket of a call of `caller` to `target`, valid for [`CALL_TICKET_SECONDS`].
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        issuer: &str,
        caller: &Workload,
        target: NodeId,
        target_deployment: Uuid,
        api: String,
        scopes: Vec<String>,
        on_behalf_of: Option<String>,
        chain: Vec<String>,
    ) -> Self {
        let t = now();
        Self {
            iss: issuer.trim_end_matches('/').to_string(),
            aud: crate::apps::workload_tokens::CALL_TICKET_AUDIENCE.into(),
            typ: crate::apps::workload_tokens::CALL_TICKET_TYP.into(),
            sub: caller.principal,
            tid: caller.tenant,
            app: caller.app,
            dep: caller.deployment,
            env: caller.environment.as_str().into(),
            target,
            tdep: target_deployment,
            api,
            scopes,
            on_behalf_of,
            chain,
            iat: t,
            nbf: t,
            exp: t + CALL_TICKET_SECONDS,
            jti: Uuid::now_v7(),
        }
    }
}

/// A verified call ticket (card G-3c).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallTicket {
    pub caller: Workload,
    pub target_app: NodeId,
    pub target_deployment: Uuid,
    pub api: String,
    pub scopes: Vec<String>,
    pub on_behalf_of: Option<String>,
    pub chain: Vec<String>,
    pub exp: i64,
    pub id: Uuid,
}

/// Checks a call ticket (card G-3c): signature, `typ`, `aud`, `iss`, times, and the claims.
pub fn verify_call_ticket(
    token: &str,
    keys: &KeySet,
    issuer: &str,
) -> Result<CallTicket, TokenError> {
    let c = keys.verify(token)?;
    if c.get("aud").and_then(Value::as_str)
        != Some(crate::apps::workload_tokens::CALL_TICKET_AUDIENCE)
    {
        return Err(bad("aud is not ruum.core"));
    }
    let (_, exp) = times_and_kind(
        &c,
        crate::apps::workload_tokens::CALL_TICKET_TYP,
        issuer,
        CALL_TICKET_SECONDS,
    )?;
    let caller = principal_claims(&c)?;
    let api = string(&c, "api")?.to_string();
    if !valid_binding_name(&api) {
        return Err(bad("api is not a valid API name"));
    }
    let raw_scopes = c
        .get("scopes")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("scopes is missing"))?;
    if raw_scopes.is_empty() || raw_scopes.len() > 50 {
        return Err(bad("scopes must have 1 to 50 items"));
    }
    let mut scopes = Vec::with_capacity(raw_scopes.len());
    for s in raw_scopes {
        let s = s
            .as_str()
            .filter(|v| crate::apps::apis::valid_scope_name(v))
            .ok_or_else(|| bad("scopes holds an invalid scope"))?;
        scopes.push(s.to_string());
    }
    let on_behalf_of = match c.get("on_behalf_of") {
        None | Some(Value::Null) => None,
        Some(_) => Some(string(&c, "on_behalf_of")?.to_string()),
    };
    let chain = parse_chain(&c)?;
    Ok(CallTicket {
        caller,
        target_app: NodeId(uuid(&c, "target")?),
        target_deployment: uuid(&c, "tdep")?,
        api,
        scopes,
        on_behalf_of,
        chain,
        exp,
        id: uuid(&c, "jti")?,
    })
}

/// A binding name of the schema (`^[a-z][a-z0-9_]{0,31}$`).
pub fn valid_binding_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// Checks a delegated token (see the module docs).
pub fn verify_delegated(token: &str, keys: &KeySet, issuer: &str) -> Result<Delegated, TokenError> {
    let c = keys.verify(token)?;
    if c.get("aud").and_then(Value::as_str) != Some(INTERNAL_AUDIENCE) {
        return Err(bad("aud is not ruum.internal"));
    }
    times_and_kind(&c, DELEGATED_TYP, issuer, DELEGATED_SECONDS)?;
    let caller = principal_claims(&c)?;
    let act = c.get("act").ok_or_else(|| bad("act is missing"))?;
    if act.get("kind").and_then(Value::as_str) != Some("app")
        || act.get("id").and_then(Value::as_str) != Some(&caller.principal.to_string())
    {
        return Err(bad("act is not the app"));
    }
    let bindings: Vec<String> = c
        .get("bindings")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("bindings is missing"))?
        .iter()
        .map(|b| b.as_str().map(str::to_string))
        .collect::<Option<_>>()
        .ok_or_else(|| bad("bindings holds a value that is not a name"))?;
    if bindings.is_empty() || !bindings.iter().all(|b| valid_binding_name(b)) {
        return Err(bad("bindings is empty or not names"));
    }
    let agent = match c.get("agent") {
        None | Some(Value::Null) => None,
        Some(_) => Some(uuid(&c, "agent")?),
    };
    let chain = parse_chain(&c)?;
    let instance = match c.get("ins") {
        None | Some(Value::Null) => None,
        Some(_) => Some(uuid(&c, "ins")?),
    };
    Ok(Delegated {
        caller,
        bindings,
        user: uuid(&c, "on_behalf_of")?,
        agent,
        chain,
        instance,
    })
}

/// A verified credential at `ruum.internal`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Credential {
    Workload(Workload),
    Delegated(Delegated),
}

impl Credential {
    /// The calling principal.
    pub fn workload(&self) -> &Workload {
        match self {
            Credential::Workload(w) => w,
            Credential::Delegated(d) => &d.caller,
        }
    }
}

/// Checks a workload token, or (when `delegated`) also a delegated token, picked by its `typ`.
pub fn verify_credential(
    token: &str,
    keys: &KeySet,
    issuer: &str,
    delegated: bool,
) -> Result<Credential, TokenError> {
    match peek_typ(token).as_deref() {
        Some(WORKLOAD_TYP) => verify_workload(token, keys, issuer).map(Credential::Workload),
        Some(DELEGATED_TYP) if delegated => {
            verify_delegated(token, keys, issuer).map(Credential::Delegated)
        }
        _ => Err(bad("not a token of this call")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::workload_tokens::{Ed25519Key, WorkloadClaims, WorkloadTokenIssuer};
    use crate::runtime::{Environment, WorkloadIdentity};

    const ISS: &str = "https://ruum.localhost";

    fn identity(env: Environment) -> WorkloadIdentity {
        WorkloadIdentity {
            tenant: TenantId(Uuid::now_v7()),
            app: NodeId(Uuid::now_v7()),
            deployment: Uuid::now_v7(),
            environment: env,
        }
    }

    fn keys(i: &WorkloadTokenIssuer) -> KeySet {
        KeySet::from_jwks(&i.jwks()).unwrap()
    }

    #[test]
    fn a_workload_token_verifies_and_names_its_principal() {
        let i = WorkloadTokenIssuer::generate(ISS);
        let id = identity(Environment::Preview);
        let w = verify_workload(i.issue(&id).unwrap().expose(), &keys(&i), ISS).unwrap();
        assert_eq!(w.principal, id.deployment);
        assert_eq!(w.deployment, id.deployment);
        assert_eq!(w.app, id.app);
        assert_eq!(w.environment, AppEnv::Preview);
        let live = identity(Environment::Live);
        let w = verify_workload(i.issue(&live).unwrap().expose(), &keys(&i), ISS).unwrap();
        assert_eq!((w.principal, w.deployment), (live.app.0, live.deployment));
    }

    /// Each bad claim is refused: typ (a delegated token as a workload token), aud, iss, exp,
    /// iat and nbf beyond the skew, a too long life, a missing claim, a live principal that is
    /// not its app, a preview whose dep is not its principal, a foreign key, a missing kid.
    #[test]
    fn bad_workload_tokens_are_refused() {
        let i = WorkloadTokenIssuer::generate(ISS);
        let ks = keys(&i);
        let id = identity(Environment::Live);
        let good = i.claims(&id);
        assert!(verify_workload(i.sign(&good).unwrap().expose(), &ks, ISS).is_ok());
        let t = now();
        type Spoil = fn(&mut WorkloadClaims, i64);
        let spoils: [(&str, Spoil); 9] = [
            ("typ app_delegated", |c, _| c.typ = DELEGATED_TYP.into()),
            ("typ app_user", |c, _| c.typ = USER_TYP.into()),
            ("aud of an app", |c, _| c.aud = format!("app:{}", c.app.0)),
            ("another issuer", |c, _| {
                c.iss = "https://evil.example".into()
            }),
            ("expired", |c, t| {
                c.iat = t - 1000;
                c.nbf = t - 1000;
                c.exp = t - 1;
            }),
            ("iat in the future", |c, t| {
                c.iat = t + 120;
                c.exp = t + 600;
            }),
            ("nbf in the future", |c, t| c.nbf = t + 120),
            ("life over 15 minutes", |c, t| {
                c.iat = t;
                c.exp = t + 901;
            }),
            ("a live principal that is not its app", |c, _| {
                c.sub = Uuid::now_v7()
            }),
        ];
        for (what, f) in spoils {
            let mut c = good.clone();
            f(&mut c, t);
            assert!(
                verify_workload(i.sign(&c).unwrap().expose(), &ks, ISS).is_err(),
                "{what} passed"
            );
        }
        // A preview whose dep is another deployment.
        let p = identity(Environment::Preview);
        let mut c = i.claims(&p);
        assert!(verify_workload(i.sign(&c).unwrap().expose(), &ks, ISS).is_ok());
        c.dep = Uuid::now_v7();
        assert!(verify_workload(i.sign(&c).unwrap().expose(), &ks, ISS).is_err());
        let other = WorkloadTokenIssuer::generate(ISS);
        assert!(verify_workload(other.sign(&good).unwrap().expose(), &ks, ISS).is_err());
        // A missing claim (env, dep).
        let k = Ed25519Key::generate();
        let ks2 = KeySet::from_jwks(&k.jwks()).unwrap();
        for claim in ["env", "dep"] {
            let mut v = serde_json::to_value(&good).unwrap();
            v.as_object_mut().unwrap().remove(claim);
            assert!(
                verify_workload(&k.sign(&v).unwrap(), &ks2, ISS).is_err(),
                "no {claim} passed"
            );
        }
        // No kid.
        let mut h = jsonwebtoken::Header::new(Algorithm::EdDSA);
        h.kid = None;
        let no_kid = jsonwebtoken::encode(&h, &good, &k.encoding).unwrap();
        assert!(verify_workload(&no_kid, &ks2, ISS).is_err());
        // Too long to read.
        assert!(peek_typ(&"a".repeat(MAX_TOKEN_BYTES + 1)).is_none());
    }

    #[test]
    fn a_delegated_token_round_trips_and_is_no_workload_token() {
        let i = WorkloadTokenIssuer::generate(ISS);
        let ks = keys(&i);
        let dep = Uuid::now_v7();
        let w = Workload {
            tenant: TenantId(Uuid::now_v7()),
            app: NodeId(Uuid::now_v7()),
            principal: dep,
            deployment: dep,
            environment: AppEnv::Preview,
        };
        let user = Uuid::now_v7();
        let t = i
            .sign_delegated(&w, vec!["doc".into()], user, None)
            .unwrap();
        let v = verify_delegated(t.expose(), &ks, ISS).unwrap();
        assert_eq!(
            (v.caller.clone(), v.user, v.bindings.clone()),
            (w, user, vec!["doc".to_string()])
        );
        // The same key set never verifies it as a workload token (typ), and a workload token
        // never passes as a delegated token.
        assert!(verify_workload(t.expose(), &ks, ISS).is_err());
        let wt = i.issue(&identity(Environment::Live)).unwrap();
        assert!(verify_delegated(wt.expose(), &ks, ISS).is_err());
        // The picker takes a delegated token only where the call allows one.
        assert!(verify_credential(t.expose(), &ks, ISS, false).is_err());
        assert!(matches!(
            verify_credential(t.expose(), &ks, ISS, true),
            Ok(Credential::Delegated(_))
        ));
        assert!(matches!(
            verify_credential(wt.expose(), &ks, ISS, false),
            Ok(Credential::Workload(_))
        ));
    }

    #[test]
    fn audiences_follow_the_environment() {
        let app = NodeId(Uuid::now_v7());
        let dep = Uuid::now_v7();
        assert_eq!(
            expected_audience(app, AppEnv::Live, app.0),
            format!("app:{}", app.0)
        );
        assert_eq!(
            expected_audience(app, AppEnv::Preview, dep),
            format!("app:{}/preview/{dep}", app.0)
        );
    }

    #[test]
    fn binding_token_round_trips_and_enforces_expiry_and_chain_rules() {
        let i = WorkloadTokenIssuer::generate(ISS);
        let ks = keys(&i);
        let app = NodeId(Uuid::now_v7());
        let target = NodeId(Uuid::now_v7());
        let bid = Uuid::now_v7();
        let caller = Workload {
            tenant: TenantId(Uuid::now_v7()),
            app,
            principal: app.0,
            deployment: Uuid::now_v7(),
            environment: AppEnv::Live,
        };
        let claims = BindingTokenClaims::new(
            ISS,
            &caller,
            target,
            bid,
            "orders".into(),
            vec!["orders.read".into()],
            None,
            None,
            Vec::new(),
        );
        let tok = i.sign_binding_token(&claims).unwrap();
        let verified = verify_binding_token(tok.expose(), &ks, ISS).unwrap();
        assert_eq!(verified.caller, caller);
        assert_eq!(verified.target_app, target);
        assert_eq!(verified.binding_id, bid);
        assert_eq!(verified.api, "orders");
        assert_eq!(verified.scopes, vec!["orders.read"]);
        assert_eq!(peek_typ(tok.expose()).as_deref(), Some(BINDING_TYP));

        // A binding token never passes as a workload or delegated token.
        assert!(verify_workload(tok.expose(), &ks, ISS).is_err());
        assert!(verify_delegated(tok.expose(), &ks, ISS).is_err());
        assert!(verify_credential(tok.expose(), &ks, ISS, true).is_err());

        // Expired token is refused.
        let mut expired = claims.clone();
        expired.iat -= 120;
        expired.nbf -= 120;
        expired.exp -= 120;
        let expired_tok = i.sign_binding_token(&expired).unwrap();
        assert!(verify_binding_token(expired_tok.expose(), &ks, ISS).is_err());

        // For a call that is open (card LR-3) only that one fault is none.
        let open = |c: &BindingTokenClaims| {
            let tok = i.sign_binding_token(c).unwrap();
            verify_binding_token_of_open_call(tok.expose(), &ks, ISS)
        };
        assert_eq!(open(&expired).unwrap().binding_id, bid);
        assert!(open(&claims).is_ok());
        let wrong: [fn(&mut BindingTokenClaims); 4] = [
            |c| c.exp = c.iat + BINDING_TOKEN_SECONDS + 1,
            |c| (c.iat, c.exp) = (c.iat + 300, c.exp + 300),
            |c| c.typ = "app_workload".into(),
            |c| c.iss = "https://other.example".into(),
        ];
        for spoil in wrong {
            let mut c = expired.clone();
            spoil(&mut c);
            assert!(open(&c).is_err(), "{c:?}");
        }
        let other = WorkloadTokenIssuer::generate(ISS);
        let foreign = other.sign_binding_token(&expired).unwrap();
        assert!(verify_binding_token_of_open_call(foreign.expose(), &ks, ISS).is_err());

        // Lifetime longer than BINDING_TOKEN_SECONDS (60 s) is refused.
        let mut long = claims.clone();
        long.exp = long.iat + BINDING_TOKEN_SECONDS + 1;
        let long_tok = i.sign_binding_token(&long).unwrap();
        assert!(verify_binding_token(long_tok.expose(), &ks, ISS).is_err());

        // Chain longer than 3 hops is refused.
        let mut too_deep = claims.clone();
        too_deep.on_behalf_of = Some(Uuid::now_v7());
        too_deep.chain = (0..4).map(|_| format!("app:{}", Uuid::now_v7())).collect();
        let deep_tok = i.sign_binding_token(&too_deep).unwrap();
        assert!(verify_binding_token(deep_tok.expose(), &ks, ISS).is_err());

        // Chain without on_behalf_of is refused.
        let mut orphan_chain = claims;
        orphan_chain.chain = vec![format!("app:{}", Uuid::now_v7())];
        let orphan_tok = i.sign_binding_token(&orphan_chain).unwrap();
        assert!(verify_binding_token(orphan_tok.expose(), &ks, ISS).is_err());
    }

    /// The claims of a signed token, without any check (tests).
    fn payload(token: &str) -> Value {
        use base64::Engine as _;
        let part = token.split('.').nth(1).unwrap();
        serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(part)
                .unwrap(),
        )
        .unwrap()
    }

    /// Card G-3c (backlog T-255): `contracts/apps/binding-token.schema.json` describes the
    /// tokens the core issues: a plain one, and a delegated one with a chain. The schema's own
    /// example passes, and a token with another `typ`, no scope or a chain of four is refused,
    /// so the check is not empty.
    #[test]
    fn issued_binding_tokens_match_their_schema() {
        const SCHEMA: &str = include_str!("../../../../contracts/apps/binding-token.schema.json");
        let schema: Value = serde_json::from_str(SCHEMA).unwrap();
        jsonschema::draft202012::meta::validate(&schema).unwrap();
        let v = jsonschema::draft202012::options()
            .should_validate_formats(true)
            .build(&schema)
            .unwrap();
        let i = WorkloadTokenIssuer::generate(ISS);
        let app = NodeId(Uuid::now_v7());
        let preview = Uuid::now_v7();
        let callers = [
            Workload {
                tenant: TenantId(Uuid::now_v7()),
                app,
                principal: app.0,
                deployment: Uuid::now_v7(),
                environment: AppEnv::Live,
            },
            Workload {
                tenant: TenantId(Uuid::now_v7()),
                app,
                principal: preview,
                deployment: preview,
                environment: AppEnv::Preview,
            },
        ];
        let mut issued = Vec::new();
        for caller in &callers {
            issued.push(BindingTokenClaims::new(
                ISS,
                caller,
                NodeId(Uuid::now_v7()),
                Uuid::now_v7(),
                "orders".into(),
                vec!["orders.read".into(), "orders.write".into()],
                None,
                None,
                Vec::new(),
            ));
            issued.push(BindingTokenClaims::new(
                ISS,
                caller,
                NodeId(Uuid::now_v7()),
                Uuid::now_v7(),
                "v1_api".into(),
                vec!["read".into()],
                Some(Uuid::now_v7()),
                None,
                vec![format!("app:{}", Uuid::now_v7()), format!("app:{}", app.0)],
            ));
        }
        for claims in &issued {
            let tok = i.sign_binding_token(claims).unwrap();
            // An issued token: it passes the platform's own check, and the schema.
            verify_binding_token(tok.expose(), &keys(&i), ISS).unwrap();
            let c = payload(tok.expose());
            let errors: Vec<String> = v.iter_errors(&c).map(|e| e.to_string()).collect();
            assert!(errors.is_empty(), "{c}: {errors:?}");
        }
        for example in schema["examples"].as_array().unwrap() {
            assert!(v.is_valid(example), "{example}");
        }
        let good = payload(i.sign_binding_token(&issued[1]).unwrap().expose());
        let mut bad = good.clone();
        bad["typ"] = json!("app_delegated");
        assert!(!v.is_valid(&bad), "another typ");
        let mut bad = good.clone();
        bad["scopes"] = json!([]);
        assert!(!v.is_valid(&bad), "no scope");
        let mut bad = good.clone();
        bad["chain"] = json!(
            (0..4)
                .map(|_| format!("app:{}", Uuid::now_v7()))
                .collect::<Vec<_>>()
        );
        assert!(!v.is_valid(&bad), "a chain of four");
        let mut bad = good;
        bad.as_object_mut().unwrap().remove("on_behalf_of");
        assert!(!v.is_valid(&bad), "a chain without on_behalf_of");
    }

    /// Card G-3c: a call ticket verifies with its key and names what the core decided; it never
    /// passes as a workload, delegated or binding token, and a token of those kinds, an expired
    /// ticket, a ticket of another key or with another `aud` never passes as a ticket.
    #[test]
    fn call_tickets_verify_and_never_pass_as_another_kind() {
        let i = WorkloadTokenIssuer::generate(ISS);
        let ks = keys(&i);
        let app = NodeId(Uuid::now_v7());
        let caller = Workload {
            tenant: TenantId(Uuid::now_v7()),
            app,
            principal: app.0,
            deployment: Uuid::now_v7(),
            environment: AppEnv::Live,
        };
        let target = NodeId(Uuid::now_v7());
        let tdep = Uuid::now_v7();
        let claims = CallTicketClaims::new(
            ISS,
            &caller,
            target,
            tdep,
            "orders".into(),
            vec!["orders.read".into()],
            Some("pairwise-subject".into()),
            vec![format!("app:{}", Uuid::now_v7())],
        );
        let tok = i.sign_call_ticket(&claims).unwrap();
        let t = verify_call_ticket(tok.expose(), &ks, ISS).unwrap();
        assert_eq!(t.caller, caller);
        assert_eq!((t.target_app, t.target_deployment), (target, tdep));
        assert_eq!(t.api, "orders");
        assert_eq!(t.scopes, vec!["orders.read"]);
        assert_eq!(t.on_behalf_of.as_deref(), Some("pairwise-subject"));
        assert_eq!(t.chain.len(), 1);
        assert_eq!(t.id, claims.jti);
        assert_eq!(i.verify_call_ticket(tok.expose()).unwrap(), t);

        assert!(verify_workload(tok.expose(), &ks, ISS).is_err());
        assert!(verify_delegated(tok.expose(), &ks, ISS).is_err());
        assert!(verify_credential(tok.expose(), &ks, ISS, true).is_err());
        assert!(verify_binding_token(tok.expose(), &ks, ISS).is_err());

        let workload = i
            .issue(&WorkloadIdentity {
                tenant: caller.tenant,
                app,
                deployment: caller.deployment,
                environment: Environment::Live,
            })
            .unwrap();
        assert!(verify_call_ticket(workload.expose(), &ks, ISS).is_err());
        let binding = i
            .sign_binding_token(&BindingTokenClaims::new(
                ISS,
                &caller,
                target,
                Uuid::now_v7(),
                "orders".into(),
                vec!["orders.read".into()],
                None,
                None,
                Vec::new(),
            ))
            .unwrap();
        assert!(verify_call_ticket(binding.expose(), &ks, ISS).is_err());

        let mut expired = claims.clone();
        expired.iat -= CALL_TICKET_SECONDS + 10;
        expired.nbf -= CALL_TICKET_SECONDS + 10;
        expired.exp -= CALL_TICKET_SECONDS + 10;
        let expired = i.sign_call_ticket(&expired).unwrap();
        assert!(verify_call_ticket(expired.expose(), &ks, ISS).is_err());
        let mut long = claims.clone();
        long.exp = long.iat + CALL_TICKET_SECONDS + 1;
        let long = i.sign_call_ticket(&long).unwrap();
        assert!(verify_call_ticket(long.expose(), &ks, ISS).is_err());
        let mut aud = claims.clone();
        aud.aud = INTERNAL_AUDIENCE.into();
        let aud = i.sign_call_ticket(&aud).unwrap();
        assert!(verify_call_ticket(aud.expose(), &ks, ISS).is_err());
        let other = WorkloadTokenIssuer::generate(ISS);
        let foreign = other.sign_call_ticket(&claims).unwrap();
        assert!(verify_call_ticket(foreign.expose(), &ks, ISS).is_err());
    }
}
