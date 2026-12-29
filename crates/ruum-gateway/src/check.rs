//! The access check of every request (`gateway.openapi.yaml`, "The check of every request" 2;
//! `docs/STEP3.md` "How an app runs" rule 3; decision 0006-10).
//!
//! - A bearer JWT in `Authorization` goes to the core first. An agent token of the audience
//!   `ruumapps` opens a preview when its user has `open_preview` and its scope allows `edit` on
//!   the app; a live host refuses it (`403`). Any other platform credential (an API token, a
//!   share-link token, another audience) is refused (`401`) and never reaches the app. A token
//!   that is not the platform's is the app's own scheme and passes unchanged.
//! - Any other `Authorization` that holds a platform secret (`secret::PLATFORM_SECRET_PREFIXES`:
//!   agent keys, app passwords, refresh tokens, invitations and so on; card GW-2) gets `401`
//!   before the session and the public checks, and never reaches the app: as a bearer value,
//!   under any other scheme, and in the user or password of `Basic` ([`refused_secret`]). A
//!   partner key passes only as the bearer value.
//! - Otherwise the app session (`__Host-ruum_app`): the core says whether it is live, bound to
//!   this app, environment and preview, and whether the person has `use` (live) or
//!   `open_preview` (preview). Without a session the visitor is sent to the sign-in; with a
//!   session but without the right, the `403` page; the app sees nothing in both cases.
//! - `access: public` (live only) passes everybody, but only while the tenant's public approval
//!   is current (backlog S-33); without it the app is treated as `access: platform`.
//! - Partner keys (`ruum_appkey_...`, card B-3a) work only on **live** apps-domain hosts (never
//!   previews; custom domains wait until W-5's tests cover them) whose deployment runs code (a
//!   sandbox): a static site cannot enforce the key's API and scopes, so it answers `403`. The gateway resolves the key's
//!   SHA-256 through the narrow lookup `ruum_partner_key_lookup` (`(tenant_id, key_id)` only),
//!   checks tenant isolation, asks the core's internal API for the key's app, API, scopes, rate,
//!   expiry and revoked state, enforces the per-key rate limit (`429`), strips `Authorization`,
//!   and signs a `Ruum-User` token with `actor: partner`, `sub: partner:<key-id>`, `name`, `api`
//!   and `scopes`, no roles and no visit.
//! - More than one `Authorization` header gets `400` before anything else: the gateway decides
//!   on the one credential it checked, so a second value (a platform token behind an app's
//!   `Basic` value) can never pass unchecked to the app (review-g1a 2; the same rule as for two
//!   `Host` headers).
//!
//! Every answer of the core is cached at most a few seconds ([`crate::core_api::CHECK_TTL`]).

use crate::Gateway;
use crate::Site;
use crate::lookup_limits::Value;
use crate::partner::ResolvedPartnerKey;
use crate::proxy::gateway_cookie;
use crate::session::APP_COOKIE;
use axum::http::HeaderMap;
use ruum_core::identity::app_sign_in::AppEnv;
use ruum_core::identity::app_sign_in::wire::{
    AgentAnswer, AppBindingAnswer, AppBindingQuery, PartnerKeyInfo, PartnerKeyQuery, SessionInfo,
};
use uuid::Uuid;

/// Who passed the check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Visitor {
    /// A visitor of a public app without a session, with the app's active `public_role` (if any).
    Anonymous { roles: Vec<String> },
    /// A signed-in person (the app session).
    User {
        info: SessionInfo,
        /// The session secret (for the visit map; never forwarded).
        session: String,
    },
    /// An agent with an agent token (previews only).
    Agent { sub: String, on_behalf_of: String },
    /// A partner calling an external API with a partner API key (live hosts only, card B-3a).
    Partner {
        key_id: Uuid,
        name: String,
        api: String,
        scopes: Vec<String>,
    },
    /// Another app of the same tenant calling an external API with a short-lived `app_binding`
    /// token (live hosts only, card B-3b).
    App {
        caller_principal: Uuid,
        caller_app_id: ruum_core::NodeId,
        api: String,
        scopes: Vec<String>,
        on_behalf_of: Option<String>,
        chain: Vec<String>,
    },
}

/// The result of the check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Forward (or serve) the request. `strip_authorization`: the gateway authenticated the
    /// request with its `Authorization` header.
    Pass {
        visitor: Visitor,
        strip_authorization: bool,
    },
    /// No credentials: go to the sign-in (`GET`/`HEAD`) or `401`.
    SignIn,
    /// A credential of the platform that may not open apps (or an unknown/revoked/expired/wrong
    /// partner key).
    Unauthorized,
    /// Known, but without the right.
    Forbidden,
    /// Partner key exceeded its per-minute rate limit: `429` with `Retry-After`.
    RateLimited { retry_after: u64 },
    /// The visitor's source sent too many values that are not valid ([`crate::lookup_limits`]), so
    /// this one was not looked up: `429` with `Retry-After`, never the `401` of a bad key, which
    /// would make a partner throw a good key away.
    TooManyUnknown { retry_after: u64 },
    /// The core could not answer: fail closed.
    Unavailable,
    /// The request is ambiguous (more than one `Authorization` header): `400`.
    BadRequest,
}

/// The visible prefix of a partner API key (`createAppApiKey`, card B-3).
pub const PARTNER_KEY_PREFIX: &str = "ruum_appkey_";

/// How many lower-case base32 characters (`[a-z2-7]`) follow [`PARTNER_KEY_PREFIX`] in a real
/// partner key (256 random bits; `ruum_core::apps::apis::generate_partner_key`).
const PARTNER_KEY_SECRET_LEN: usize = 52;

/// Whether `token` has the exact form of a partner key: [`PARTNER_KEY_PREFIX`] and 52 characters
/// of `[a-z2-7]`. Any other value is refused like an unknown key, with no hash and no database
/// lookup (review of B-3a, required change 3).
fn well_formed_partner_key(token: &str) -> bool {
    token.strip_prefix(PARTNER_KEY_PREFIX).is_some_and(|rest| {
        rest.len() == PARTNER_KEY_SECRET_LEN
            && rest
                .bytes()
                .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
    })
}

/// Whether the site was reached through its own apps-domain host name. A site resolved any
/// other way (a custom domain, card W-5, names the site by the custom host) is refused to
/// partner keys until a test covers that path (review of B-3a, required change 2).
fn on_apps_domain_host(site_name: &str, host: &crate::host::AppHost, apps_domain: &str) -> bool {
    site_name == host.name(&apps_domain.trim_matches('.').to_ascii_lowercase())
}

/// The token of `Authorization: Bearer <token>` when it has the form of a JWT (three base64url
/// parts), or a partner key; `None` for any other value (the app's own scheme).
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let v = headers
        .get(http::header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .trim();
    let (scheme, token) = v.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    let jwt = token.split('.').count() == 3
        && token.split('.').all(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        });
    (jwt || token.starts_with(PARTNER_KEY_PREFIX)).then_some(token)
}

/// The bytes that a lenient base64 reader (Node's `Buffer.from`) gets from `value`: both alphabets,
/// other characters skipped, no padding needed.
fn lenient_base64(value: &[u8]) -> Vec<u8> {
    use base64::Engine as _;
    use base64::alphabet::STANDARD;
    use base64::engine::{GeneralPurpose, GeneralPurposeConfig};
    let mut clean: Vec<u8> = value
        .iter()
        .take_while(|b| **b != b'=')
        .filter_map(|b| match b {
            b'-' => Some(b'+'),
            b'_' => Some(b'/'),
            b if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/') => Some(*b),
            _ => None,
        })
        .collect();
    if clean.len() % 4 == 1 {
        clean.pop();
    }
    let config = GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_padding_mode(base64::engine::DecodePaddingMode::RequireNone)
        .with_decode_allow_trailing_bits(true);
    GeneralPurpose::new(&STANDARD, config)
        .decode(clean)
        .unwrap_or_default()
}

/// The prefix of the platform secret that `Authorization` holds and that this gateway does not
/// take there (card GW-2): the raw value, or what base64 hides (`Basic`; read under every scheme,
/// as an app may name its own). A partner key as the bearer value is not refused here:
/// [`check_partner`] decides on it.
fn refused_secret(headers: &HeaderMap) -> Option<&'static str> {
    use ruum_core::identity::secret::platform_secret_in;
    let value = headers.get(http::header::AUTHORIZATION)?.as_bytes();
    if bearer(headers).is_some_and(|t| t.starts_with(PARTNER_KEY_PREFIX)) {
        return None;
    }
    platform_secret_in(value).or_else(|| {
        let credentials = value
            .trim_ascii()
            .splitn(2, |b| b.is_ascii_whitespace())
            .last()?;
        platform_secret_in(&lenient_base64(credentials))
    })
}

/// Whether the request has at most one `Authorization` header.
fn one_authorization(headers: &HeaderMap) -> bool {
    headers
        .get_all(http::header::AUTHORIZATION)
        .iter()
        .nth(1)
        .is_none()
}

/// The check of one request (see the module docs).
pub async fn check(gw: &Gateway, site: &Site, headers: &HeaderMap) -> Outcome {
    check_inner(gw, site, headers, true).await
}

/// Rechecks credentials for an already-open WebSocket or long answer without counting against
/// partner or app binding rate limits (an app binding recheck writes no telemetry row either). It
/// runs in a task of its own ([`crate::recheck`]), which has no source ([`crate::lookup_limits`]).
///
/// A call of another app goes on when only its token ended ([`check_app_binding`]). The other
/// credentials end what is open when their time is over: a sign-in and a partner key were given for
/// that long, and an agent's token (15 minutes, previews only) is what limits an agent whose
/// sign-in or key was withdrawn, because the core does not ask for that at each check.
pub(crate) async fn recheck(gw: &Gateway, site: &Site, headers: &HeaderMap) -> Outcome {
    check_inner(gw, site, headers, false).await
}

/// Whether a partner key opens `site`'s app: a key of another app or tenant, a revoked and an
/// expired one do not.
fn key_is_good(info: &PartnerKeyInfo, site: &Site) -> bool {
    info.app_id == site.resolved.app_id
        && !info.revoked
        && info.expires_at > ruum_core::now().unix_timestamp()
}

/// What the core says about the key with `hash` for `site`: `None` for a key that is unknown or
/// another tenant's (isolation: it is refused like an unknown key). `Err`: no answer (logged).
async fn partner_key(
    gw: &Gateway,
    site: &Site,
    hash: [u8; 32],
) -> Result<Option<PartnerKeyInfo>, ()> {
    let resolved = gw.partner_keys.lookup(hash).await.map_err(|e| {
        tracing::warn!(target: "ruum::gateway", error = %e, "the partner key lookup failed");
    })?;
    let Some(query) = resolved.and_then(|r| partner_query(site, &r)) else {
        return Ok(None);
    };
    gw.core.partner_key(&query).await.map_err(|e| {
        tracing::warn!(target: "ruum::gateway", error = %e, "the partner key check failed");
    })
}

/// The question to the core about a key; none for a key of another tenant.
fn partner_query(site: &Site, key: &ResolvedPartnerKey) -> Option<PartnerKeyQuery> {
    (key.tenant_id == site.resolved.tenant_id).then_some(PartnerKeyQuery {
        tenant_id: site.resolved.tenant_id,
        app_id: site.resolved.app_id,
        key_id: key.key_id,
    })
}

/// [`partner_key`] from the caches alone; `None` when a question is needed.
fn cached_partner_key(gw: &Gateway, site: &Site, hash: [u8; 32]) -> Option<Option<PartnerKeyInfo>> {
    let resolved = gw.partner_keys.get_cached(hash)?;
    match resolved.and_then(|r| partner_query(site, &r)) {
        Some(query) => gw.core.cached_partner_key(&query),
        None => Some(None),
    }
}

async fn check_partner(gw: &Gateway, site: &Site, token: &str, count_rate: bool) -> Outcome {
    // Partner keys work on live apps-domain hosts only (never previews; custom domains wait until
    // W-5's tests cover them).
    if site.info.environment != AppEnv::Live {
        return Outcome::Forbidden;
    }
    // Choice for custom domains (card B-3a; W-5 adds them): partner keys are refused there. The
    // guard does not depend on W-5's `Site.custom_domain` field: a custom-domain site carries the
    // custom host as its name, which never equals its apps-domain host name.
    if !on_apps_domain_host(&site.name, &site.host, &gw.config.apps_domain) {
        return Outcome::Forbidden;
    }
    // Only code can enforce the token's `api` and `scopes`: a static site would serve any of its
    // files to the key (Kimi review of B-3a, finding 1). So a partner key passes only to a
    // sandbox deployment (or the fixed upstream of the gateway's own tests).
    if !site.info.sandbox && gw.upstreams.get(site.resolved.deployment_id).is_none() {
        return Outcome::Forbidden;
    }
    // A value that cannot be a key costs no hash, no cache slot and no database call.
    if !well_formed_partner_key(token) {
        return Outcome::Unauthorized;
    }
    let hash = ruum_core::identity::secret::sha256(token);
    let info = match cached_partner_key(gw, site, hash) {
        Some(info) => info,
        None => {
            let value = Value::partner_key(site.resolved.app_id, &hash);
            let lookup = match gw.lookup_limits.enter(value).await {
                Ok(lookup) => lookup,
                Err(retry_after) => return Outcome::TooManyUnknown { retry_after },
            };
            let info = partner_key(gw, site, hash).await;
            let good =
                |i: &Option<PartnerKeyInfo>| i.as_ref().is_some_and(|i| key_is_good(i, site));
            lookup.answered(info.as_ref().ok().map(good));
            match info {
                Ok(info) => info,
                Err(()) => return Outcome::Unavailable,
            }
        }
    };
    let Some(info) = info.filter(|i| key_is_good(i, site)) else {
        return Outcome::Unauthorized;
    };
    if !info.api_open {
        return Outcome::Forbidden;
    }
    if count_rate
        && let Some(retry_after) = gw
            .partner_rates
            .hit(info.key_id, info.rate_limit_per_minute)
    {
        return Outcome::RateLimited { retry_after };
    }
    Outcome::Pass {
        visitor: Visitor::Partner {
            key_id: info.key_id,
            name: info.name,
            api: info.api,
            scopes: info.scopes,
        },
        strip_authorization: true,
    }
}

/// `count_rate` is false for a recheck: the core then neither counts the check against the caller's
/// rate nor writes a telemetry row (review of B-3b, required change 2). The token lives 60 s and
/// cannot be renewed, so it says who may begin a call: a recheck passes when it has ended, as long
/// as the binding and the rights are there (card LR-3).
async fn check_app_binding(gw: &Gateway, site: &Site, token: &str, count_rate: bool) -> Outcome {
    // App binding tokens work on live apps-domain hosts only (never previews or custom domains),
    // and only when the called deployment runs code (sandbox or fixed test upstream).
    if site.info.environment != AppEnv::Live {
        return Outcome::Forbidden;
    }
    if !on_apps_domain_host(&site.name, &site.host, &gw.config.apps_domain) {
        return Outcome::Forbidden;
    }
    if !site.info.sandbox && gw.upstreams.get(site.resolved.deployment_id).is_none() {
        return Outcome::Forbidden;
    }
    if token.len() > ruum_core::apps::runtime_tokens::MAX_TOKEN_BYTES {
        return Outcome::Unauthorized;
    }
    let value = Value::app_call(site.resolved.app_id, token);
    let lookup = match gw.lookup_limits.enter(value).await {
        Ok(lookup) => lookup,
        Err(retry_after) => return Outcome::TooManyUnknown { retry_after },
    };
    let answer = gw
        .core
        .app_binding(&AppBindingQuery {
            tenant_id: site.resolved.tenant_id,
            app_id: site.resolved.app_id,
            token: token.to_string(),
            recheck: !count_rate,
        })
        .await;
    let valid = |a: &AppBindingAnswer| !matches!(a, AppBindingAnswer::Unauthorized);
    lookup.answered(answer.as_ref().ok().map(valid));
    match answer {
        Ok(AppBindingAnswer::Allowed(info)) => {
            if count_rate && info.expires_at <= ruum_core::now().unix_timestamp() {
                return Outcome::Unauthorized;
            }
            Outcome::Pass {
                visitor: Visitor::App {
                    caller_principal: info.caller_principal,
                    caller_app_id: info.caller_app_id,
                    api: info.api,
                    scopes: info.scopes,
                    on_behalf_of: info.on_behalf_of,
                    chain: info.chain,
                },
                strip_authorization: true,
            }
        }
        Ok(AppBindingAnswer::Unauthorized) => Outcome::Unauthorized,
        Ok(AppBindingAnswer::Forbidden) => Outcome::Forbidden,
        Ok(AppBindingAnswer::RateLimited { retry_after }) => Outcome::RateLimited { retry_after },
        Err(e) => {
            tracing::warn!(target: "ruum::gateway", error = %e, "the app binding check failed");
            Outcome::Unavailable
        }
    }
}

async fn check_inner(gw: &Gateway, site: &Site, headers: &HeaderMap, count_rate: bool) -> Outcome {
    if !one_authorization(headers) {
        return Outcome::BadRequest;
    }
    if let Some(kind) = refused_secret(headers) {
        tracing::warn!(
            target: "ruum::security",
            event = "gateway.platform_secret_refused",
            kind,
            tenant = %site.resolved.tenant_id,
            app = %site.resolved.app_id,
            "a request with a platform secret in Authorization was refused; it did not reach the app"
        );
        return Outcome::Unauthorized;
    }
    if let Some(token) = bearer(headers) {
        if token.starts_with(PARTNER_KEY_PREFIX) {
            return check_partner(gw, site, token, count_rate).await;
        }
        match ruum_core::apps::runtime_tokens::peek_typ(token).as_deref() {
            Some(ruum_core::apps::workload_tokens::BINDING_TYP) => {
                return check_app_binding(gw, site, token, count_rate).await;
            }
            Some(
                ruum_core::apps::workload_tokens::WORKLOAD_TYP
                | ruum_core::apps::workload_tokens::DELEGATED_TYP,
            ) => {
                // Workload and delegated tokens are strictly for ruum.internal, never the gateway.
                return Outcome::Unauthorized;
            }
            _ => {}
        }
        let agent_answer = match gw.core.cached_agent(&site.binding, token) {
            Some(answer) => Ok(answer),
            None => {
                let value = Value::bearer(&site.binding, token);
                let lookup = match gw.lookup_limits.enter(value).await {
                    Ok(lookup) => lookup,
                    Err(retry_after) => return Outcome::TooManyUnknown { retry_after },
                };
                let answer = gw.core.agent(&site.binding, token).await;
                let valid = |a: &AgentAnswer| matches!(a, AgentAnswer::Agent { .. });
                lookup.answered(answer.as_ref().ok().map(valid));
                answer
            }
        };
        match agent_answer {
            Err(e) => {
                tracing::warn!(target: "ruum::gateway", error = %e, "the agent check failed");
                return Outcome::Unavailable;
            }
            Ok(AgentAnswer::Agent {
                allowed,
                sub,
                on_behalf_of,
            }) => {
                if site.info.environment != AppEnv::Preview || !allowed {
                    return Outcome::Forbidden;
                }
                return Outcome::Pass {
                    visitor: Visitor::Agent { sub, on_behalf_of },
                    strip_authorization: true,
                };
            }
            Ok(AgentAnswer::Platform) => return Outcome::Unauthorized,
            Ok(AgentAnswer::Foreign) => {}
        }
    }
    let public_open = site.info.environment == AppEnv::Live
        && site.info.access == "public"
        && site.info.public_approved;
    let public_roles = || -> Vec<String> {
        if public_open && let Some(role) = &site.info.public_role {
            vec![role.clone()]
        } else {
            Vec::new()
        }
    };
    let session = match gateway_cookie(headers, APP_COOKIE) {
        Some(secret) => match gw.core.cached_session(&site.binding, &secret) {
            Some(info) => info.map(|i| (i, secret)),
            None => {
                let value = Value::session(&site.binding, &secret);
                let lookup = match gw.lookup_limits.enter(value).await {
                    Ok(lookup) => lookup,
                    Err(retry_after) => return Outcome::TooManyUnknown { retry_after },
                };
                let info = gw.core.session(&site.binding, &secret).await;
                lookup.answered(info.as_ref().ok().map(Option::is_some));
                match info {
                    Ok(info) => info.map(|i| (i, secret)),
                    Err(e) => {
                        tracing::warn!(target: "ruum::gateway", error = %e, "the session check failed");
                        return Outcome::Unavailable;
                    }
                }
            }
        },
        None => None,
    };
    match session {
        Some((mut info, session)) => {
            if info.allowed {
                Outcome::Pass {
                    visitor: Visitor::User { info, session },
                    strip_authorization: false,
                }
            } else if public_open {
                // Signed-in outsider (not a member / no own `use` right on the app): admitted
                // only because the app is open to everyone; gets the explicit `public_role`
                // (or none), never the app's `default` role (decision 0010).
                info.roles = public_roles();
                Outcome::Pass {
                    visitor: Visitor::User { info, session },
                    strip_authorization: false,
                }
            } else {
                Outcome::Forbidden
            }
        }
        None if public_open => Outcome::Pass {
            visitor: Visitor::Anonymous {
                roles: public_roles(),
            },
            strip_authorization: false,
        },
        None => Outcome::SignIn,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn auth(v: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(
            http::header::AUTHORIZATION,
            HeaderValue::from_str(v).unwrap(),
        );
        h
    }

    #[test]
    fn only_jwts_and_partner_keys_are_the_gateways_bearers() {
        assert_eq!(bearer(&auth("Bearer aaa.bbb.ccc")), Some("aaa.bbb.ccc"));
        assert_eq!(bearer(&auth("bearer eyJ.eyJ.sig-_")), Some("eyJ.eyJ.sig-_"));
        assert!(bearer(&auth("Bearer ruum_appkey_abc")).is_some());
        for other in [
            "Basic YXBwOnQ2b3du",
            "Bearer opaque-session-id",
            "Bearer a.b",
            "Bearer a..c",
            "Bearer a.b.c.d",
            "Token a.b.c",
        ] {
            assert_eq!(bearer(&auth(other)), None, "{other}");
        }
        assert_eq!(bearer(&HeaderMap::new()), None);
    }

    #[test]
    fn only_well_formed_partner_keys_are_looked_up() {
        let good = format!("{PARTNER_KEY_PREFIX}{}", "a2b3c4d5e6f7".repeat(4) + "abcd");
        assert_eq!(
            good.len(),
            PARTNER_KEY_PREFIX.len() + PARTNER_KEY_SECRET_LEN
        );
        assert!(well_formed_partner_key(&good));
        let real = ruum_core::apps::apis::generate_partner_key();
        assert!(well_formed_partner_key(&real.secret));
        let long = format!("{PARTNER_KEY_PREFIX}{}", "a".repeat(10_000));
        let short = &good[..good.len() - 1];
        let longer = format!("{good}a");
        let upper = good
            .to_ascii_uppercase()
            .replace("RUUM_APPKEY_", PARTNER_KEY_PREFIX);
        let digit = format!("{}1", &good[..good.len() - 1]);
        let eight = format!("{}8", &good[..good.len() - 1]);
        let pad = format!("{}=", &good[..good.len() - 1]);
        let slash = format!("{}/", &good[..good.len() - 1]);
        let underscore = format!("{}_", &good[..good.len() - 1]);
        let non_ascii = format!("{}\u{e9}", &good[..good.len() - 2]);
        for bad in [
            PARTNER_KEY_PREFIX,
            "ruum_appkey_abc",
            short,
            &longer,
            &long,
            &upper,
            &digit,
            &eight,
            &pad,
            &slash,
            &underscore,
            &non_ascii,
            "RUUM_APPKEY_aaaa",
        ] {
            assert!(!well_formed_partner_key(bad), "{bad:.40}");
        }
    }

    #[test]
    fn only_the_apps_domain_host_name_of_a_site_takes_partner_keys() {
        let host = crate::host::AppHost {
            tenant_slug: "acme".into(),
            app_slug: "orders".into(),
            short_id: None,
        };
        assert!(on_apps_domain_host(
            "orders.acme.apps.example",
            &host,
            "apps.example"
        ));
        assert!(on_apps_domain_host(
            "orders.acme.apps.example",
            &host,
            ".Apps.Example."
        ));
        // A custom-domain site (card W-5) names the site by the custom host.
        assert!(!on_apps_domain_host(
            "shop.example.com",
            &host,
            "apps.example"
        ));
        let custom = crate::host::AppHost {
            tenant_slug: "acme".into(),
            app_slug: String::new(),
            short_id: None,
        };
        assert!(!on_apps_domain_host(
            "shop.example.com",
            &custom,
            "apps.example"
        ));
    }

    /// Card GW-2: a platform secret in `Authorization` is found in every form; the app's own
    /// values are not.
    #[test]
    fn platform_secrets_in_authorization_are_refused_in_every_form() {
        use base64::Engine as _;
        use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
        for p in ruum_core::identity::secret::PLATFORM_SECRET_PREFIXES {
            let s = format!("{p}{}", "Ab1-_".repeat(9));
            let user = STANDARD.encode(format!("{s}:"));
            let password = STANDARD.encode(format!("mari@example.com:{s}"));
            let urlsafe = URL_SAFE_NO_PAD.encode(format!("\u{ff}\u{fe}:{s}"));
            let mut forms = vec![
                s.clone(),
                format!("Token {s}"),
                format!("ApiKey id=1,key=\"{s}\""),
                format!("Bearer x {s}"),
                format!("Basic {s}"),
                format!("Basic {user}"),
                format!("basic\t{password}"),
                format!("Basic   {password}"),
                format!("Custom {password}"),
                format!("Basic {urlsafe}"),
                format!("Token {}", s.to_ascii_uppercase()),
            ];
            if *p != PARTNER_KEY_PREFIX {
                forms.push(format!("Bearer {s}"));
                forms.push(format!("Bearer {s}.b.c"));
            }
            for f in forms {
                assert_eq!(refused_secret(&auth(&f)), Some(*p), "{f}");
            }
        }
        // A header value that is not text.
        let mut raw = HeaderMap::new();
        raw.insert(
            http::header::AUTHORIZATION,
            HeaderValue::from_bytes(b"Token \xff ruum_agent_x").unwrap(),
        );
        assert_eq!(refused_secret(&raw), Some("ruum_agent_"));
        for own in [
            "Basic YXBwOnQ2b3du",
            "Bearer opaque-session-id",
            "Bearer aaa.bbb.ccc",
            "Bearer ruum_appkey_abc",
            "Bearer ruum-things",
            "Basic",
            "",
        ] {
            assert_eq!(refused_secret(&auth(own)), None, "{own}");
        }
        assert_eq!(refused_secret(&HeaderMap::new()), None);
    }

    #[test]
    fn two_authorization_headers_are_refused() {
        assert!(one_authorization(&HeaderMap::new()));
        assert!(one_authorization(&auth("Basic YXBwOnQ2b3du")));
        let mut two = auth("Basic YXBwOnQ2b3du");
        two.append(
            http::header::AUTHORIZATION,
            HeaderValue::from_static("Bearer aaa.bbb.ccc"),
        );
        assert!(!one_authorization(&two));
    }
}
