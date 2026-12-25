//! The Ruum admin console of platform admins (design 12.3, decision 22, card ADMIN-1).
//!
//! Public apps and custom domains are off for every tenant until a Ruum platform admin turns
//! them on for that tenant (design 9.5 and 13). This module is the smallest console that does it:
//! who a platform admin is, the list of tenants with their approvals, and the change of an
//! approval with a reason. The contract is `contracts/admin/openapi.yaml` (decision 0006-17); the
//! routes are in `ruum-api` (`routes/admin.rs`).
//!
//! # Who is a platform admin
//!
//! A server setting, `RUUM_PLATFORM_ADMINS`, lists identities as `<issuer>#<subject>`: the OIDC
//! issuer and the `sub` claim of a sign-in. Never an email (design 4.2: an email alone allows
//! account takeover). A request is a platform admin's request only when all of these hold:
//!
//! - it comes with the web session cookie of a person: no bearer token (agents, native clients,
//!   share links), no app password, no agent scope;
//! - the session was made by a sign-in with a listed identity ([`IdentityStore::session_identity`]),
//!   and that identity is still linked to the session's user. Other identities linked to the same
//!   account do not count: a Microsoft identity linked later by a verified email does not make
//!   its holder an admin.
//!
//! An empty or missing setting means no platform admins: the console refuses everyone. A setting
//! that does not parse stops the server at start (fail closed, [`PlatformAdmins::parse`]).
//!
//! Agents never use the console (design 19.3: approving public apps is a person's decision), so
//! the console has no MCP tool.
//!
//! # Audit
//!
//! Each change writes `platform.app_approval_changed` into the audit log of the changed tenant,
//! in the same transaction as the change ([`crate::apps::AppService::set_tenant_approval_audited`]).
//! The actor is the admin's user; `data` holds the requested change, the state before and after,
//! the reason, and the admin's role in the tenant. The tenant's owners and admins read it in their
//! own audit log, so the entry holds none of the admin's personal data beyond their user ID: no
//! client IP, no user agent and no sign-in identity (`<issuer>#<subject>`, which can be a global
//! provider ID). The identity stays on the platform side, in `tenant_app_settings.*_approved_by`;
//! the client IP goes only to the server log line of the change.
//!
//! # Telling spaces apart (card ADMIN-2)
//!
//! Each tenant row shows its app address slug, its ID and its owners: the first
//! [`OWNERS_SHOWN`] owners with their display name and primary email (only a verified one), and
//! the number of owners. The email is account data that a platform admin may see (design 8.5);
//! only platform admins get it, it is never used to match or merge accounts (design 4.2) and it
//! is never logged.
//!
//! # Plans (card PLAN-ADMIN)
//!
//! A platform admin sets a space's plan with a reason ([`plan::set_plan`]); a smaller plan is
//! refused while the space holds more than it allows, and its other lower limits need the
//! admin's confirmation. See [`plan`].
//!
//! # Not here yet
//!
//! Suspension of a tenant, blocking an app, abuse reports and system health (design 12.3),
//! the separate admin origin and Zitadel organisation with passkeys only (decision 0006 E-3), and
//! a second admin's agreement: backlog ADMIN-2 to ADMIN-6.

use crate::Services;
use crate::actor::{Actor, Context};
use crate::apps::store::{ApprovalChange, TenantAppSettings};
use crate::audit::NewAuditEntry;
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::identity::{Authenticated, Identity, check_name};
use crate::ids::{TenantId, UserId};
use crate::tenants::{MemberRole, Plan, TenantKind, TenantOwner, TenantOwners};
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::OffsetDateTime;

/// The audit action of a change of approvals.
pub const APPROVAL_CHANGED: &str = "platform.app_approval_changed";
/// The longest reason of a change, in characters.
pub const REASON_MAX: usize = 500;
/// A change needs a sign-in at most this many minutes old (Kimi review of ADMIN-1, finding 2):
/// a stolen or forgotten admin cookie, which lives up to 30 days, cannot change approvals. The
/// interim step before the admin origin with passkeys only (decision 0006 E-3, backlog ADMIN-3).
pub const WRITE_SIGN_IN_MINUTES: i64 = 60;
/// The default and the largest page of [`list_tenants`].
pub const DEFAULT_PAGE: u32 = 50;
pub const MAX_PAGE: u32 = 200;

/// One listed platform admin: an OIDC issuer and a subject at that issuer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdminIdentity {
    pub issuer: String,
    pub subject: String,
}

impl AdminIdentity {
    /// `<issuer>#<subject>`, the form of the setting and of `*_approved_by`.
    pub fn label(&self) -> String {
        format!("{}#{}", self.issuer, self.subject)
    }
}

/// The platform admins of the server (`RUUM_PLATFORM_ADMINS`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlatformAdmins {
    list: Vec<AdminIdentity>,
}

impl PlatformAdmins {
    /// No platform admins: the console refuses everyone.
    pub fn none() -> Self {
        Self::default()
    }

    /// Reads the setting: entries separated by commas or white space, each
    /// `<issuer>#<subject>`. The issuer is an `https://` URL (or `http://` for `localhost` and
    /// `*.localhost`), without a fragment, query or trailing slash; the subject is 1 to 255
    /// printable characters without white space, `#` or `,`. `None` or an empty value is no
    /// admins. An entry that does not fit is an error that names its position, never its value
    /// (the caller stops the server).
    pub fn parse(setting: Option<&str>) -> std::result::Result<Self, String> {
        let mut list = Vec::new();
        for (n, entry) in setting
            .unwrap_or_default()
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|e| !e.is_empty())
            .enumerate()
        {
            let bad = |why: &str| format!("RUUM_PLATFORM_ADMINS: entry {} {why}", n + 1);
            let (issuer, subject) = entry
                .rsplit_once('#')
                .ok_or_else(|| bad("is not <issuer>#<subject>"))?;
            if !valid_issuer(issuer) {
                return Err(bad(
                    "has an issuer that is not an https URL without a trailing slash",
                ));
            }
            if subject.is_empty()
                || subject.chars().count() > 255
                || subject.chars().any(|c| c.is_control() || c == '#')
            {
                return Err(bad("has an empty or invalid subject"));
            }
            let id = AdminIdentity {
                issuer: issuer.to_string(),
                subject: subject.to_string(),
            };
            if !list.contains(&id) {
                list.push(id);
            }
        }
        Ok(Self { list })
    }

    /// The number of listed identities.
    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// The issuers of the listed identities, for the start check against the OIDC issuer.
    pub fn issuers(&self) -> impl Iterator<Item = &str> {
        self.list.iter().map(|a| a.issuer.as_str())
    }

    /// Whether this identity is listed. Exact comparison: issuer and subject are case-sensitive.
    pub fn contains(&self, issuer: &str, subject: &str) -> bool {
        self.list
            .iter()
            .any(|a| a.issuer == issuer && a.subject == subject)
    }
}

fn valid_issuer(issuer: &str) -> bool {
    let Ok(u) = url::Url::parse(issuer) else {
        return false;
    };
    let local = u
        .host_str()
        .is_some_and(|h| h == "localhost" || h.ends_with(".localhost"));
    let scheme_ok = u.scheme() == "https" || (u.scheme() == "http" && local);
    scheme_ok
        && u.host_str().is_some()
        && u.fragment().is_none()
        && u.query().is_none()
        && u.username().is_empty()
        && u.password().is_none()
        && !issuer.ends_with('/')
}

/// A platform admin's request: the admin's user and the identity of the sign-in.
#[derive(Clone, Debug)]
pub struct PlatformAdmin {
    pub user: UserId,
    pub identity: AdminIdentity,
    /// When the admin signed in (the session's start). Writes need a recent one
    /// ([`WRITE_SIGN_IN_MINUTES`]).
    pub signed_in_at: OffsetDateTime,
}

/// What the console says about the caller (`getAdminAccess`).
#[derive(Clone, Debug, Serialize)]
pub struct Access {
    pub platform_admin: bool,
    /// The identity of the sign-in of a person's web session (`<issuer>#<subject>`), so the
    /// person can ask for it to be listed; `None` for other credentials or a session without one.
    pub sign_in_identity: Option<String>,
}

/// `403 permission_denied`, hint `platform_admin_required`.
pub fn platform_admin_required() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::PermissionDenied,
            "only a Ruum platform admin can use the admin console",
        )
        .with_hint("platform_admin_required"),
    )
}

/// The identity of the person's web session, when the request is one: a user actor with the
/// session cookie, no scope and no bound tenant.
async fn session_identity(
    services: &Services,
    who: &Authenticated,
) -> Result<Option<(Identity, OffsetDateTime)>> {
    let person = who.actor.is_user()
        && who.actor.on_behalf_of.is_none()
        && who.scope.is_none()
        && who.bound_tenant.is_none();
    let (true, Some(session)) = (person, who.session_id) else {
        return Ok(None);
    };
    let user = UserId(who.actor.actor.id.0);
    Ok(services
        .identity
        .session_identity(session)
        .await?
        .filter(|(i, _)| i.user_id == user))
}

/// What the console says about the caller: whether it is a platform admin's request, and the
/// identity of the sign-in.
pub async fn access(
    services: &Services,
    admins: &PlatformAdmins,
    who: &Authenticated,
) -> Result<Access> {
    let identity = session_identity(services, who).await?.map(|(i, _)| i);
    Ok(Access {
        platform_admin: identity
            .as_ref()
            .is_some_and(|i| admins.contains(&i.issuer, &i.subject)),
        sign_in_identity: identity.map(|i| format!("{}#{}", i.issuer, i.subject)),
    })
}

/// The platform admin of the request, or `403 platform_admin_required` for everyone else
/// (people who are not listed, agents, share links, app passwords, bearer tokens).
pub async fn require_platform_admin(
    services: &Services,
    admins: &PlatformAdmins,
    who: &Authenticated,
) -> Result<PlatformAdmin> {
    match session_identity(services, who).await? {
        Some((i, signed_in_at)) if admins.contains(&i.issuer, &i.subject) => Ok(PlatformAdmin {
            user: i.user_id,
            identity: AdminIdentity {
                issuer: i.issuer,
                subject: i.subject,
            },
            signed_in_at,
        }),
        _ => Err(platform_admin_required()),
    }
}

/// `403 permission_denied`, hint `platform_admin_sign_in_again`: the admin's sign-in is older than
/// [`WRITE_SIGN_IN_MINUTES`].
pub fn sign_in_again() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::PermissionDenied,
            "changes in the admin console need a sign-in from the last hour",
        )
        .with_hint("platform_admin_sign_in_again"),
    )
}

/// The approvals of a tenant (`AppTenantApproval` of the main contract).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub public_apps: bool,
    pub custom_domains: bool,
}

impl Approval {
    fn of(s: Option<&TenantAppSettings>) -> Self {
        Self {
            public_apps: s.is_some_and(|s| s.public_apps_approved),
            custom_domains: s.is_some_and(|s| s.custom_domains_approved),
        }
    }
}

/// One tenant in the console (`AdminTenant`).
#[derive(Clone, Debug, Serialize)]
pub struct AdminTenant {
    pub id: TenantId,
    pub name: String,
    pub kind: TenantKind,
    pub plan: Plan,
    pub region: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// The tenant part of app addresses once it is fixed, else `None`.
    pub app_slug: Option<String>,
    pub app_approval: Approval,
    /// The first owners of the tenant (at most [`OWNERS_SHOWN`], the earliest to join first),
    /// so that two spaces with the same name can be told apart (card ADMIN-2, backlog P-151).
    pub owners: Vec<AdminOwner>,
    /// How many owners the tenant has (may be more than `owners` shows).
    pub owner_count: u32,
}

/// The most owners [`AdminTenant::owners`] shows.
pub const OWNERS_SHOWN: u32 = 3;

/// An owner of a tenant in the console (`AdminOwner`).
///
/// The email is account data that a platform admin may see (design 8.5): only the primary
/// email, only when a trusted provider verified it, and only in answers to platform admins. It is
/// never used to match or merge accounts (design 4.2) and never written to a log.
#[derive(Clone, Debug, Serialize)]
pub struct AdminOwner {
    pub user_id: UserId,
    pub display_name: String,
    pub email: Option<String>,
}

impl AdminOwner {
    fn of(o: TenantOwner) -> Self {
        Self {
            user_id: o.user_id,
            display_name: o.display_name,
            email: o.verified_email,
        }
    }
}

fn owners_part(owners: Option<TenantOwners>) -> (Vec<AdminOwner>, u32) {
    let o = owners.unwrap_or_default();
    (o.first.into_iter().map(AdminOwner::of).collect(), o.count)
}

/// The console row of `t`, with the owners from [`crate::tenants::TenantStore::owners_of`].
async fn admin_tenant(
    services: &Services,
    t: crate::tenants::Tenant,
    owners: Option<TenantOwners>,
) -> Result<AdminTenant> {
    let settings = services.apps.store().tenant_settings(t.id).await?;
    Ok(tenant_row(t, settings.as_ref(), owners))
}

/// [`admin_tenant`] with the settings of the tenant.
fn tenant_row(
    t: crate::tenants::Tenant,
    s: Option<&TenantAppSettings>,
    owners: Option<TenantOwners>,
) -> AdminTenant {
    let (owners, owner_count) = owners_part(owners);
    AdminTenant {
        id: t.id,
        name: t.name,
        kind: t.kind,
        plan: t.plan,
        region: t.region,
        created_at: t.created_at,
        app_slug: s.map(|s| s.slug.clone()),
        app_approval: Approval::of(s),
        owners,
        owner_count,
    }
}

/// The owners of one tenant.
async fn owners_of_one(services: &Services, tenant: TenantId) -> Result<Option<TenantOwners>> {
    Ok(services
        .tenants
        .owners_of(&[tenant], OWNERS_SHOWN)
        .await?
        .remove(&tenant))
}

/// Every tenant, in ID order, at most `limit` (default [`DEFAULT_PAGE`], at most [`MAX_PAGE`])
/// after `after`; and the ID to pass for the next page, when there may be one. Platform admins
/// only.
pub async fn list_tenants(
    services: &Services,
    _admin: &PlatformAdmin,
    after: Option<TenantId>,
    limit: Option<u32>,
) -> Result<(Vec<AdminTenant>, Option<TenantId>)> {
    let limit = limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
    let tenants = services.tenants.list_all(after, limit).await?;
    let next = (tenants.len() == limit as usize)
        .then(|| tenants.last().map(|t| t.id))
        .flatten();
    let ids: Vec<TenantId> = tenants.iter().map(|t| t.id).collect();
    let mut owners = services.tenants.owners_of(&ids, OWNERS_SHOWN).await?;
    let settings = services.apps.store().settings_of_tenants(&ids).await?;
    let items = tenants
        .into_iter()
        .map(|t| {
            let (s, o) = (settings.get(&t.id), owners.remove(&t.id));
            tenant_row(t, s, o)
        })
        .collect();
    Ok((items, next))
}

/// One tenant. Platform admins only; an unknown tenant is `404`.
pub async fn get_tenant(
    services: &Services,
    _admin: &PlatformAdmin,
    tenant: TenantId,
) -> Result<AdminTenant> {
    let t = services.tenants.find(tenant).await?;
    let owners = owners_of_one(services, t.id).await?;
    admin_tenant(services, t, owners).await
}

/// A change of approvals (`AppApprovalChange`): `None` keeps a value.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRequest {
    pub public_apps: Option<bool>,
    pub custom_domains: Option<bool>,
    pub reason: String,
}

/// Turns public apps or custom domains on or off for `tenant`, with a reason. Platform admins
/// only; an unknown tenant is `404`; a change without a value or with a reason that is empty,
/// longer than [`REASON_MAX`] or holds control characters is `422`. The change and its audit
/// entry ([`APPROVAL_CHANGED`]) are written together. `client` is the IP and user agent of the
/// request, for the server log line of the change only (never the audit entry, which the tenant
/// reads).
pub async fn set_app_approval(
    services: &Services,
    admin: &PlatformAdmin,
    tenant: TenantId,
    req: ApprovalRequest,
    client: &crate::audit::events::ClientInfo,
) -> Result<AdminTenant> {
    if req.public_apps.is_none() && req.custom_domains.is_none() {
        return Err(Error::Api(
            ApiError::new(
                ErrorCode::ValidationFailed,
                "give public_apps, custom_domains or both",
            )
            .with_hint("/public_apps"),
        ));
    }
    if crate::now() - admin.signed_in_at > time::Duration::minutes(WRITE_SIGN_IN_MINUTES) {
        return Err(sign_in_again());
    }
    let reason = check_name("the reason", &req.reason, REASON_MAX)?;
    let t = services.tenants.find(tenant).await?;
    // Recorded, not refused: the only admin may approve a space they belong to (the person's
    // own space on staging). The entry says so, for a later review.
    let role: Option<MemberRole> = services.tenants.role_of(t.id, admin.user).await?;
    let by = admin.identity.label();
    let ctx = Context {
        tenant: t.id,
        actor: Actor::user(admin.user),
        scope: None,
        idempotency_key: None,
    };
    // No `.client(..)` and no `by`: the entry is read by the tenant, and the admin's IP, browser
    // and provider ID are the admin's personal data (design 8.5, review of ADMIN-1).
    let entry = NewAuditEntry::new(APPROVAL_CHANGED)
        .target("tenant", t.id)
        .data(json!({
            "public_apps": req.public_apps,
            "custom_domains": req.custom_domains,
            "reason": reason,
            "admin_role_in_tenant": role,
        }));
    let after = services
        .apps
        .set_tenant_approval_audited(
            ApprovalChange {
                public_apps: req.public_apps,
                custom_domains: req.custom_domains,
                by: by.clone(),
            },
            &ctx,
            entry,
            services.audit.as_ref(),
        )
        .await?;
    tracing::info!(
        tenant = %t.id,
        admin = %admin.user,
        ip = client.ip.as_deref().unwrap_or("-"),
        public_apps = after.public_apps_approved,
        custom_domains = after.custom_domains_approved,
        "a platform admin changed the app approvals of a tenant"
    );
    let (owners, owner_count) = owners_part(owners_of_one(services, t.id).await?);
    Ok(AdminTenant {
        id: t.id,
        name: t.name,
        kind: t.kind,
        plan: t.plan,
        region: t.region,
        created_at: t.created_at,
        app_slug: Some(after.slug.clone()),
        app_approval: Approval::of(Some(&after)),
        owners,
        owner_count,
    })
}

pub mod plan;

pub use plan::{PLAN_CHANGED, PlanRequest, set_plan};

#[cfg(test)]
mod tests;
