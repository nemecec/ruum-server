//! Custom domains for web apps (card W-5; design 9.5; `docs/STEP3.md` "Host names and slugs",
//! "System lookups" and card W-5; decision 0006-1, 0006-12, 0006-16).
//!
//! # Operations
//!
//! - `listAppDomains` (`view` on the app): returns the app's default URL and all custom domains
//!   with their verification/certificate state, required DNS records (`CNAME` and `TXT`), and
//!   any error message.
//! - `addAppDomain` (users only, `manage` on the app, owner/admin in a team tenant with hint
//!   `tenant_admin_required`, server switch `RUUM_APPS_CUSTOM_DOMAINS` and tenant approval
//!   `Tenant.app_approval.custom_domains` with hint `custom_domains_not_allowed`): validates and
//!   normalizes the host (lower-case, IDNA checked, no wildcard, contract pattern), refuses hosts
//!   under a Ruum domain or already `active` in another tenant (`409 conflict`, never naming any
//!   tenant), and inserts a `pending_dns` row with a 192-bit random TXT verification token
//!   (stored as SHA-256 hash and compared in constant time; the token itself is public DNS data
//!   returned in `dns_records`). Pending rows are unique per tenant, never block another tenant,
//!   and expire after 7 days (`failed`). Writes `app.domain_added`.
//! - `removeAppDomain` (`manage` on the app; agents may remove within their scope, never add):
//!   deletes the domain row and writes `app.domain_removed`, which invalidates the gateway cache.
//!
//! # Verification and daily re-check
//!
//! [`AppService::verify_domains_once`] runs on a bounded worker (never on the request path) using
//! [`resolver::DomainResolver`]:
//!
//! - Pending rows whose 7-day window (`pending_expires_at`) has elapsed transition to `failed`.
//! - `pending_dns` rows are checked for both `TXT _ruum-challenge.<host>` (constant-time hash
//!   match) and `CNAME <host>` pointing to the configured apps edge name. When both match, the
//!   row moves to `pending_certificate`.
//! - `active` rows are re-checked daily (every 24 hours), also while their app is in the trash
//!   (so a restore never brings back a host whose proof went stale; Kimi review 2 of W-5). The
//!   re-check looks at both records (review of W-5, change 1):
//!   - `CNAME <host>` no longer pointing at the edge name: the row moves back to `pending_dns` at
//!     once (no traffic reaches Ruum without the CNAME, so this costs no availability, and a new
//!     DNS owner cannot keep a Ruum sign-in target alive by re-publishing the old public TXT);
//!   - `TXT` missing: `txt_missing_since` is recorded; after 3 days (72 hours from
//!     `txt_missing_since`) the row moves back to `pending_dns` with a fresh 7-day pending window;
//!     a `TXT` record seen again before that clears `txt_missing_since`.
//!
//!   - the CNAME and the TXT query are independent: a CNAME answer that does not point at the
//!     edge revokes the row also when the TXT query got no answer.
//!
//!   A row back in `pending_dns` is no longer served (`ruum_app_domain_lookup` returns only
//!   `active` rows). While `txt_missing_since` is set, the row is still served, but it is no
//!   sign-in target: `loginStart` with `app_host` refuses it ([`DomainStore::is_active_for_app`]).
//! - A DNS answer that does not arrive (timeout, `SERVFAIL`, a lame delegation, network error)
//!   is no proof (second review of W-5, T-196). A new DNS owner can make the queries fail on
//!   purpose (for example a lame `NS` delegation of `_ruum-challenge.<host>`) without knowing the
//!   token, so a missing answer must never keep an old proof alive:
//!   - it changes no proof time: it records only `last_attempt_at` (and, on an `active` row, the
//!     warning [`NO_ANSWER_WARNING`]);
//!   - an `active` row is a sign-in target only while its last attempt got an answer
//!     (`last_attempt_at` not newer than `last_checked_at`) and that answered check is at most
//!     [`SIGN_IN_PROOF_MAX_HOURS`] (2 x the daily re-check) old, so a queue backlog cannot keep an
//!     old proof valid either. Serving stays: without the CNAME no traffic reaches Ruum;
//!   - an `active` row whose last attempt got no answer is due again after
//!     [`UNANSWERED_RETRY_MINUTES`], not after a day, so one lost answer stops sign-in for about
//!     an hour, not for a day;
//!   - an `active` row with no answered re-check for [`TXT_MISSING_GRACE_DAYS`] (3 days) goes
//!     back to `pending_dns` with a fresh 7-day window, as a TXT record missing for 3 days does
//!     ([`NO_ANSWER_REVOKED_ERROR`]). The first answered check that sees both records ends the
//!     grace (it moves `last_checked_at`).
//!
//!   The due queue orders rows by their last check or attempt, oldest first, so rows that never
//!   answer take turns with the others and cannot hold every batch (Kimi review 2 of W-5).
//! - Each outcome carries the time its DNS answers arrived; a store applies it only when the row
//!   has no newer check, so a slow, older answer never overrides a newer one. Activation keeps
//!   the proof time in `last_checked_at`, and a newer "records missing" outcome moves the row
//!   back to `pending_dns` from any live state, also after an older proof verified or activated
//!   it meanwhile.
//!
//! # Edge certificates and activation
//!
//! Certificates come from the edge's on-demand TLS (Caddy calling `/internal/tls-ask`, never ACME
//! in the gateway). `tls_ask` answers `200` for custom hosts in `active` state, or in
//! `pending_certificate` state with a usable proof (below), when the app is not trashed and the
//! server switch is on, and `404` for everything else. On the first HTTPS request reaching the
//! gateway for a `pending_certificate` host (proving Caddy issued the certificate and completed
//! TLS), the gateway calls the core to move the row to `active` and record one
//! `Meter::DomainCertificates` usage event charged to the app.
//!
//! A `pending_certificate` proof is usable (for `tls_ask` and for activation) only while it is
//! at most [`PROOF_FRESH_SECONDS`] old and no newer attempt went unanswered (`last_attempt_at`
//! not newer than `last_checked_at`): the T-196 rule on the pending path, so a former DNS
//! controller whose re-check now gets no answer cannot claim the host with a proof from minutes
//! before (Kimi review of W-5 round 2). The next answered re-check that sees both records makes
//! the proof usable again. A row that
//! was active before (revoked, then verified again) is not charged again: the edge keeps the
//! certificate it already has (Kimi review 2 of W-5). A domain removed and added again is a new
//! row and is charged again.

pub mod memory;
pub mod postgres;
pub mod resolver;

#[cfg(test)]
mod conformance;
#[cfg(test)]
mod tests;

use super::AppService;
use crate::actor::{Actor, Context};
use crate::authz::{self, Role};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::{NodeId, TenantId};
use crate::tenants::{MemberRole, TenantKind};
use crate::usage::{Charged, Meter, UsageEvent};
use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

/// How long a `pending_dns` or `pending_certificate` domain remains pending before failing.
pub const PENDING_EXPIRY_DAYS: i64 = 7;
/// How often an `active` custom domain's TXT record is re-checked (daily).
pub const ACTIVE_RECHECK_HOURS: i64 = 24;
/// How long an `active` domain may be missing its TXT record before returning to `pending_dns`.
/// The same grace applies to an `active` domain whose re-checks get no DNS answer at all.
pub const TXT_MISSING_GRACE_DAYS: i64 = 3;
/// The oldest answered re-check that still makes an `active` domain a sign-in target (2 x
/// [`ACTIVE_RECHECK_HOURS`]; second review of W-5, T-196).
pub const SIGN_IN_PROOF_MAX_HOURS: i64 = 2 * ACTIVE_RECHECK_HOURS;
/// How soon an `active` domain whose last re-check got no DNS answer is checked again.
pub const UNANSWERED_RETRY_MINUTES: i64 = 60;
/// Minimum interval between DNS checks for a `pending_dns` row in the background sweeper.
pub const PENDING_RECHECK_SECONDS: i64 = 30;
/// How fresh the DNS proof of a `pending_certificate` row must be for the gateway's first request
/// to activate it (the verifier re-checks such rows every round, so a proof older than this means
/// the verifier has not seen the records lately; Kimi review of W-5, finding 1).
pub const PROOF_FRESH_SECONDS: i64 = 15 * 60;
/// Maximum number of custom domains allowed per app (`403 quota_exceeded` beyond this). The store
/// checks it in the same unit as the insert, so concurrent adds cannot pass it.
pub const MAX_DOMAINS_PER_APP: usize = 20;
/// Prefix of the DNS TXT verification record name (`_ruum-challenge.<host>`).
pub const TXT_PREFIX: &str = "_ruum-challenge.";
/// Longest custom host: `_ruum-challenge.<host>` must still be a DNS name of at most 253
/// characters (Kimi review 2 of W-5).
pub const MAX_CUSTOM_HOST_LEN: usize = 253 - TXT_PREFIX.len();
/// Prefix of the random TXT verification token value.
pub const TXT_TOKEN_PREFIX: &str = "ruum-verify=";
/// Number of random bytes in a TXT verification token (192 bits >= 128 bits).
pub const TXT_TOKEN_BYTES: usize = 24;
/// Maximum concurrent DNS checks inside one verification round.
pub const VERIFY_CONCURRENCY: usize = 8;
/// Maximum domains checked or expired in a single sweeper batch.
pub const VERIFY_BATCH: u32 = 100;
/// How often the server runs the custom domain verification worker.
pub const VERIFY_EVERY: Duration = Duration::from_secs(60);

/// Built-in Ruum domains that can never be added as custom domains (including all subdomains).
pub const BUILT_IN_FORBIDDEN_DOMAINS: &[&str] = &[
    "ruum.space",
    "ruumapps.net",
    "ruum.localhost",
    "ruumapps.localhost",
];

/// Error recorded when a pending custom domain expires after 7 days.
pub const PENDING_EXPIRED_ERROR: &str =
    "DNS verification timed out after 7 days; remove and add the domain again to retry";
/// Error recorded when another tenant already activated the host.
pub const DOMAIN_IN_USE_ERROR: &str = "this domain is already active";
/// Error recorded on a `pending_certificate` row of another space when a newer DNS proof for the
/// same host wins (the TXT proof decides; the message names no space).
pub const PROOF_SUPERSEDED_ERROR: &str =
    "a newer DNS verification of this domain was seen; check the TXT record";
/// Error recorded when the daily re-check of an active domain no longer sees the CNAME to the edge.
pub const CNAME_LOST_ERROR: &str =
    "the CNAME record no longer points to Ruum; recreate it to verify the domain again";
/// Warning recorded on an active domain while its TXT record is missing during the 3-day grace.
pub const TXT_MISSING_WARNING: &str =
    "TXT verification record not found; domain will stop serving if missing for 3 days";
/// Error recorded when an active domain returns to `pending_dns` after 3 days without TXT.
pub const TXT_MISSING_REVOKED_ERROR: &str =
    "TXT verification record was missing for 3 days; recreate the TXT record to verify again";
/// Warning recorded on an active domain while its last re-check got no DNS answer (no sign-in
/// on the domain until an answer arrives).
pub const NO_ANSWER_WARNING: &str = "the DNS records could not be checked (no DNS answer); \
    sign-in on this domain waits for an answer, and the domain stops serving after 3 days \
    without one";
/// Error recorded when an active domain returns to `pending_dns` after 3 days without any DNS
/// answer.
pub const NO_ANSWER_REVOKED_ERROR: &str = "the DNS records could not be checked for 3 days (no \
    DNS answer); check the CNAME and TXT records and the DNS servers of the domain";

// ---------------------------------------------------------------------------- config

/// Configuration of custom domains (`AppConfig.custom_domains`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomDomainsConfig {
    /// Server switch `RUUM_APPS_CUSTOM_DOMAINS` (default `false`). When off, `addAppDomain`
    /// answers `403 custom_domains_not_allowed` even if the tenant has platform approval, and
    /// `tls_ask` refuses custom domains.
    pub enabled: bool,
    /// Target host name for the `CNAME` record (`RUUM_APPS_CUSTOM_DOMAIN_CNAME`, default
    /// `edge.<apps_domain>`).
    pub cname_target: String,
    /// Lower-case domain suffixes under which custom domains are refused with `409 conflict`
    /// (built-in Ruum domains, `apps_domain`, plus `RUUM_APPS_FORBIDDEN_DOMAINS`).
    pub forbidden_domains: Vec<String>,
}

impl CustomDomainsConfig {
    /// Default configuration for `apps_domain`: switch off, CNAME target `edge.<apps_domain>`,
    /// built-in Ruum domains plus `apps_domain` forbidden.
    pub fn for_apps_domain(apps_domain: &str) -> Self {
        let domain = apps_domain.trim().trim_matches('.').to_ascii_lowercase();
        let cname_target = if domain.is_empty() {
            "edge.ruumapps.net".into()
        } else {
            format!("edge.{domain}")
        };
        let mut forbidden: Vec<String> = BUILT_IN_FORBIDDEN_DOMAINS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        if !domain.is_empty() && !forbidden.contains(&domain) {
            forbidden.push(domain);
        }
        Self {
            enabled: false,
            cname_target,
            forbidden_domains: forbidden,
        }
    }

    /// Reads custom domain settings from the process environment.
    pub fn from_env(apps_domain: &str) -> Self {
        Self::from_lookup(apps_domain, |k| std::env::var(k).ok())
    }

    /// Reads custom domain settings using `get` (testable without mutating process env).
    pub fn from_lookup(apps_domain: &str, get: impl Fn(&str) -> Option<String>) -> Self {
        let mut cfg = Self::for_apps_domain(apps_domain);
        if let Some(raw) = get("RUUM_APPS_CUSTOM_DOMAINS") {
            cfg.enabled = parse_switch(&raw);
        }
        if let Some(raw) = get("RUUM_APPS_CUSTOM_DOMAIN_CNAME") {
            let trimmed = raw.trim().trim_matches('.').to_ascii_lowercase();
            if !trimmed.is_empty() {
                cfg.cname_target = trimmed;
            }
        }
        if let Some(raw) = get("RUUM_APPS_FORBIDDEN_DOMAINS") {
            for entry in raw.split([',', ' ', '\t', '\n']) {
                let d = entry.trim().trim_matches('.').to_ascii_lowercase();
                if !d.is_empty() && !cfg.forbidden_domains.contains(&d) {
                    cfg.forbidden_domains.push(d);
                }
            }
        }
        cfg
    }

    /// Returns `true` if `host` (already lower-cased, no trailing dot) equals or is a subdomain of
    /// any forbidden Ruum domain.
    pub fn is_forbidden_host(&self, host: &str) -> bool {
        self.forbidden_domains.iter().any(|suffix| {
            host == suffix
                || (host.len() > suffix.len()
                    && host.ends_with(suffix)
                    && host.as_bytes()[host.len() - suffix.len() - 1] == b'.')
        })
    }
}

/// Parses an environment switch (`on`/`true`/`1`/`yes` => `true`, anything else => `false`).
pub fn parse_switch(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "on" | "true" | "1" | "yes"
    )
}

// ---------------------------------------------------------------------------- wire & domain types

/// `AppDomain.state` (`app_domain_state` enum of migration 0011).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DomainState {
    PendingDns,
    PendingCertificate,
    Active,
    Failed,
}

impl DomainState {
    pub fn as_str(self) -> &'static str {
        match self {
            DomainState::PendingDns => "pending_dns",
            DomainState::PendingCertificate => "pending_certificate",
            DomainState::Active => "active",
            DomainState::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "pending_dns" => Some(DomainState::PendingDns),
            "pending_certificate" => Some(DomainState::PendingCertificate),
            "active" => Some(DomainState::Active),
            "failed" => Some(DomainState::Failed),
            _ => None,
        }
    }
}

/// `AppDomain.dns_records[].type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DnsRecordKind {
    #[serde(rename = "CNAME")]
    Cname,
    #[serde(rename = "TXT")]
    Txt,
}

/// One DNS record in `AppDomain.dns_records`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DnsRecord {
    #[serde(rename = "type")]
    pub kind: DnsRecordKind,
    pub name: String,
    pub value: String,
}

/// `AppDomain` of `contracts/openapi.yaml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppDomain {
    pub id: Uuid,
    pub host: String,
    pub state: DomainState,
    pub dns_records: Vec<DnsRecord>,
    pub error: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// `AppDomainList` of `contracts/openapi.yaml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppDomainList {
    pub default_url: String,
    pub items: Vec<AppDomain>,
}

/// `AddAppDomainRequest` of `contracts/openapi.yaml`.
#[derive(Clone, Debug, Deserialize)]
pub struct AddAppDomain {
    pub host: String,
}

/// A row of `app_domains`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DomainRow {
    pub tenant_id: TenantId,
    pub id: Uuid,
    pub app_node_id: NodeId,
    pub host: String,
    pub state: DomainState,
    pub txt_token_hash: [u8; 32],
    pub txt_token: Option<String>,
    pub error: Option<String>,
    pub certificate_expires_at: Option<OffsetDateTime>,
    pub pending_expires_at: Option<OffsetDateTime>,
    pub last_checked_at: Option<OffsetDateTime>,
    pub txt_missing_since: Option<OffsetDateTime>,
    pub activated_at: Option<OffsetDateTime>,
    /// When the verifier last asked DNS and got no answer (no proof; only for the due queue).
    pub last_attempt_at: Option<OffsetDateTime>,
    pub created_by: Actor,
    pub created_at: OffsetDateTime,
}

/// A new custom domain to insert.
#[derive(Clone, Debug)]
pub struct NewDomain {
    pub id: Uuid,
    pub app_node_id: NodeId,
    pub host: String,
    pub txt_token_hash: [u8; 32],
    pub txt_token: String,
    pub pending_expires_at: OffsetDateTime,
    pub created_at: OffsetDateTime,
}

/// Outcome of [`DomainStore::insert`] (a short-lived answer, so the row is not boxed).
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InsertOutcome {
    Inserted(DomainRow),
    /// The host is already `active` in another (or this) tenant.
    ConflictActive,
    /// The same tenant already has a row for this host (pending, active, or failed).
    ConflictTenantHost,
    /// The app already has [`MAX_DOMAINS_PER_APP`] custom domains.
    QuotaExceeded,
}

/// What [`DomainStore::activate_pending`] activated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Activation {
    pub tenant_id: TenantId,
    pub app_node_id: NodeId,
    /// `false` when the row was active before (revoked, then verified again): no new certificate
    /// is charged.
    pub first: bool,
}

/// Result of one background DNS verification check on a row. Every `now` is the time the DNS
/// answers arrived; a store applies an outcome only when the row's `last_checked_at` is not newer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckUpdate {
    /// Both TXT and CNAME records matched; transition `pending_dns` -> `pending_certificate`.
    PendingVerified { now: OffsetDateTime },
    /// One or both DNS records are missing/wrong; stay (or go back to) `pending_dns`, also when
    /// an older proof moved the row on meanwhile.
    PendingStillWaiting { now: OffsetDateTime, error: String },
    /// The re-check of a `pending_certificate` row still saw both records; refresh the proof time.
    CertificateStillVerified { now: OffsetDateTime },
    /// The re-check of a `pending_certificate` row no longer saw both records; back to
    /// `pending_dns`, so a stale proof never activates (also when the row was activated
    /// meanwhile with the older proof).
    CertificateLost { now: OffsetDateTime, error: String },
    /// Daily re-check of an `active` domain saw a matching TXT record; clear `txt_missing_since`.
    ActiveVerified { now: OffsetDateTime },
    /// Daily re-check of an `active` domain did not find the TXT record, still within 3-day grace.
    ActiveTxtMissing {
        now: OffsetDateTime,
        first_seen: OffsetDateTime,
    },
    /// TXT record has been missing for >= 3 days; move `active` -> `pending_dns` so the gateway
    /// stops serving it.
    ActiveRevoked {
        now: OffsetDateTime,
        pending_expires_at: OffsetDateTime,
    },
    /// The re-check of an `active` domain saw no CNAME to the edge; move `active` -> `pending_dns`
    /// at once.
    ActiveCnameLost {
        now: OffsetDateTime,
        pending_expires_at: OffsetDateTime,
    },
    /// The re-checks of an `active` domain got no DNS answer for [`TXT_MISSING_GRACE_DAYS`]; move
    /// `active` -> `pending_dns`. A store applies it only while the row's last answered check
    /// (`last_checked_at`) is at or before `answered_before`, so an answer that arrived meanwhile
    /// wins. It records `now` as an attempt, not as a proof time.
    ActiveUnanswered {
        now: OffsetDateTime,
        answered_before: OffsetDateTime,
        pending_expires_at: OffsetDateTime,
    },
    /// DNS gave no answer (timeout, `SERVFAIL`, network error): no state or proof changes; only
    /// `last_attempt_at` (and on an `active` row the warning [`NO_ANSWER_WARNING`]), so the row
    /// goes to the back of the due queue and an `active` row is no sign-in target meanwhile.
    Unreachable { now: OffsetDateTime },
}

impl CheckUpdate {
    /// The time of the outcome.
    pub fn at(&self) -> OffsetDateTime {
        match self {
            CheckUpdate::PendingVerified { now }
            | CheckUpdate::PendingStillWaiting { now, .. }
            | CheckUpdate::CertificateStillVerified { now }
            | CheckUpdate::CertificateLost { now, .. }
            | CheckUpdate::ActiveVerified { now }
            | CheckUpdate::ActiveTxtMissing { now, .. }
            | CheckUpdate::ActiveRevoked { now, .. }
            | CheckUpdate::ActiveCnameLost { now, .. }
            | CheckUpdate::ActiveUnanswered { now, .. }
            | CheckUpdate::Unreachable { now } => *now,
        }
    }
}

/// Summary of one [`AppService::verify_domains_once`] pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VerifyStats {
    pub expired: u64,
    pub checked: u64,
    pub verified: u64,
    pub revoked: u64,
}

// ---------------------------------------------------------------------------- host & token rules

/// Normalizes and validates a requested custom domain host name:
/// - trims surrounding whitespace;
/// - rejects wildcards (`*`), ports, paths, schemes, IP literals, and invalid IDNA names;
/// - converts internationalized names to ASCII punycode via UTS #46 (`url::Host::parse`);
/// - enforces the exact OpenAPI / database pattern:
///   `^(?=.{4,253}$)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$`.
pub fn normalize_host(raw: &str) -> Result<String> {
    let bad =
        |msg: &str| Error::Api(ApiError::new(ErrorCode::ValidationFailed, msg).with_hint("host"));
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(bad("host name must not be empty"));
    }
    if trimmed.contains('*') {
        return Err(bad("wildcard host names are not allowed"));
    }
    if trimmed.contains("://")
        || trimmed.contains('/')
        || trimmed.contains(':')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('@')
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(bad(
            "host must be a plain domain name without scheme, port, or path",
        ));
    }
    if trimmed.starts_with('.') || trimmed.ends_with('.') || trimmed.contains("..") {
        return Err(bad(
            "host must not start or end with a dot or have empty labels",
        ));
    }
    // IDNA UTS #46 validation and ASCII punycode conversion via `url::Host::parse`.
    let ascii = match url::Host::parse(&trimmed.to_lowercase()) {
        Ok(url::Host::Domain(d)) => d,
        Ok(url::Host::Ipv4(_) | url::Host::Ipv6(_)) => {
            return Err(bad("IP addresses cannot be used as custom domains"));
        }
        Err(_) => {
            return Err(bad("host is not a valid domain name"));
        }
    };
    if !is_valid_ascii_host(&ascii) {
        return Err(bad(
            "host must be a valid domain name (4 to 253 characters, letters, digits, hyphens, and a TLD)",
        ));
    }
    if ascii.len() > MAX_CUSTOM_HOST_LEN {
        return Err(bad(&format!(
            "host must have at most {MAX_CUSTOM_HOST_LEN} characters, so that the TXT record \
             name {TXT_PREFIX}<host> is a valid DNS name"
        )));
    }
    Ok(ascii)
}

/// Checks `^(?=.{4,253}$)([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$`.
pub fn is_valid_ascii_host(host: &str) -> bool {
    if host.len() < 4 || host.len() > 253 {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    let Some((tld, rest)) = labels.split_last() else {
        return false;
    };
    if tld.len() < 2 || tld.len() > 63 || !tld.bytes().all(|b| b.is_ascii_lowercase()) {
        return false;
    }
    for label in rest {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        let edge_ok = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        if !edge_ok(bytes[0]) || !edge_ok(bytes[bytes.len() - 1]) {
            return false;
        }
        if !bytes.iter().all(|&b| edge_ok(b) || b == b'-') {
            return false;
        }
    }
    true
}

/// Generates a random TXT verification token (192 bits of entropy, prefixed with `ruum-verify=`)
/// and its SHA-256 hash.
pub fn generate_txt_token() -> (String, [u8; 32]) {
    let mut bytes = [0u8; TXT_TOKEN_BYTES];
    rand::fill(&mut bytes[..]);
    let token = format!("{TXT_TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes));
    let hash = hash_txt_token(&token);
    (token, hash)
}

/// SHA-256 hash of a TXT verification token.
pub fn hash_txt_token(token: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(token.as_bytes());
    h.finalize().into()
}

/// Constant-time comparison of a DNS TXT record value against the stored SHA-256 token hash.
pub fn txt_token_matches(candidate: &str, expected_hash: &[u8; 32]) -> bool {
    let got = hash_txt_token(candidate.trim());
    crate::identity::secret::constant_time_eq(&got, expected_hash)
}

/// Builds the `dns_records` list for a domain row.
pub fn dns_records_for(host: &str, cname_target: &str, txt_token: Option<&str>) -> Vec<DnsRecord> {
    let mut records = vec![DnsRecord {
        kind: DnsRecordKind::Cname,
        name: host.to_string(),
        value: cname_target.to_string(),
    }];
    if let Some(tok) = txt_token {
        records.push(DnsRecord {
            kind: DnsRecordKind::Txt,
            name: format!("{TXT_PREFIX}{host}"),
            value: tok.to_string(),
        });
    }
    records
}

fn domain_view(row: &DomainRow, cname_target: &str) -> AppDomain {
    AppDomain {
        id: row.id,
        host: row.host.clone(),
        state: row.state,
        dns_records: dns_records_for(&row.host, cname_target, row.txt_token.as_deref()),
        error: row.error.clone(),
        created_at: row.created_at,
    }
}

fn custom_domains_not_allowed() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::PermissionDenied,
            "custom domains are not enabled for this space",
        )
        .with_hint("custom_domains_not_allowed"),
    )
}

fn tenant_admin_required() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::PermissionDenied,
            "only a space owner or admin can add a custom domain",
        )
        .with_hint("tenant_admin_required"),
    )
}

fn host_conflict() -> Error {
    Error::Api(
        ApiError::new(ErrorCode::Conflict, "this domain cannot be added")
            .with_hint("choose a different domain name"),
    )
}

fn host_in_this_space() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "this space already has an entry for this domain",
        )
        .with_hint("remove the existing entry of this domain first (removeAppDomain)"),
    )
}

fn domain_quota_exceeded() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::QuotaExceeded,
            format!("an app can have at most {MAX_DOMAINS_PER_APP} custom domains"),
        )
        .with_hint("remove an unused custom domain first"),
    )
}

// ---------------------------------------------------------------------------- store trait

/// Storage border for `app_domains` (memory and Postgres; one conformance suite tests both).
#[async_trait]
pub trait DomainStore: Send + Sync {
    /// Lists all custom domains of `app` in `tenant`, ordered by creation time.
    async fn list_for_app(&self, tenant: TenantId, app: NodeId) -> Result<Vec<DomainRow>>;

    /// Reads one custom domain of `app` in `tenant`.
    async fn get(&self, tenant: TenantId, app: NodeId, id: Uuid) -> Result<Option<DomainRow>>;

    /// Inserts a new `pending_dns` custom domain and writes `app.domain_added` in one unit. The
    /// unit also counts the app's rows and refuses the insert at [`MAX_DOMAINS_PER_APP`]
    /// (serialized per app, so concurrent adds cannot pass the limit).
    async fn insert(&self, ctx: &Context, domain: NewDomain) -> Result<InsertOutcome>;

    /// Removes a custom domain of `app` in `tenant` and writes `app.domain_removed` in one unit.
    async fn remove(&self, ctx: &Context, app: NodeId, id: Uuid) -> Result<Option<DomainRow>>;

    /// Deletes all custom domains of `app` (called by the app purge hook).
    async fn remove_app(&self, tenant: TenantId, app: NodeId) -> Result<()>;

    /// Returns `true` if `host` is an `active` custom domain of `(tenant, app)`, the app is not
    /// trashed, the last re-check got an answer (`last_attempt_at` not newer than
    /// `last_checked_at`), that answered check is at most [`SIGN_IN_PROOF_MAX_HOURS`] older than
    /// `now`, and it saw both records (`txt_missing_since` not set). Used by `loginStart` to
    /// validate custom-domain sign-in redirects.
    async fn is_active_for_app(
        &self,
        tenant: TenantId,
        app: NodeId,
        host: &str,
        now: OffsetDateTime,
    ) -> Result<bool>;

    /// Cross-tenant 1-bit lookup for `/internal/tls-ask`: `true` iff `host` is `active`, or
    /// `pending_certificate` with a usable proof (checked at or after `now - PROOF_FRESH_SECONDS`
    /// and no newer unanswered attempt), not expired, and its app is not trashed.
    async fn tls_ask_known(&self, host: &str) -> Result<bool>;

    /// Atomically transitions the `pending_certificate` row for `host` with the newest DNS proof
    /// (not expired, app not trashed, proof checked at or after `now - PROOF_FRESH_SECONDS`, no
    /// attempt newer than the proof that got no answer) to
    /// `active`, and fails every other pending row of that host in other tenants. Returns
    /// `Some` only when this call performed the transition (so the certificate meter is recorded
    /// once), with `first` false for a row that was active before.
    async fn activate_pending(&self, host: &str, now: OffsetDateTime)
    -> Result<Option<Activation>>;

    /// Expires up to `limit` pending rows (`pending_dns` or `pending_certificate`) whose
    /// `pending_expires_at <= now` to `failed`.
    async fn expire_pending(&self, now: OffsetDateTime, limit: u32) -> Result<u64>;

    /// Returns up to `limit` domains due for DNS verification (`pending_dns` and
    /// `pending_certificate` not yet expired of apps not in the trash, and `active` domains due
    /// for the daily re-check, also of apps in the trash), oldest last check or attempt first.
    /// An `active` domain whose last attempt got no answer is due again after
    /// [`UNANSWERED_RETRY_MINUTES`] (or after `active_recheck`, when that is shorter).
    async fn due_for_verification(
        &self,
        now: OffsetDateTime,
        pending_recheck: time::Duration,
        active_recheck: time::Duration,
        limit: u32,
    ) -> Result<Vec<DomainRow>>;

    /// Applies the result of a DNS verification check to one row. `PendingVerified` also moves
    /// every other tenant's `pending_certificate` row of the same host back to `pending_dns`
    /// (the newest proof decides). An outcome older than the row's `last_checked_at` changes
    /// nothing.
    async fn record_check(&self, tenant: TenantId, id: Uuid, update: CheckUpdate) -> Result<()>;

    /// Narrow active-only host lookup returning `(tenant_id, app_node_id)` (mirrors
    /// `ruum_app_domain_lookup`).
    async fn lookup_active(&self, host: &str) -> Result<Option<(TenantId, NodeId)>>;
}

/// Deletes an app's custom domains when the app is purged.
pub(crate) struct DomainPurge(pub(crate) Arc<dyn DomainStore>);

#[async_trait]
impl super::provider::PurgeHook for DomainPurge {
    async fn app_purged(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        self.0.remove_app(tenant, app).await
    }
}

// ---------------------------------------------------------------------------- AppService methods

impl AppService {
    /// Lists the default address and custom domains of `app` (`listAppDomains`, needs `view`).
    pub async fn list_app_domains(&self, ctx: &Context, app: NodeId) -> Result<AppDomainList> {
        super::refuse_share_link(ctx)?;
        let node = self.app_node(ctx, app).await?;
        let default_url = self.urls(ctx.tenant, &node).await?.live();
        let rows = self.deps.domains.list_for_app(ctx.tenant, app).await?;
        let cname = &self.deps.config.custom_domains.cname_target;
        let items = rows.iter().map(|r| domain_view(r, cname)).collect();
        Ok(AppDomainList { default_url, items })
    }

    /// Adds a custom domain to `app` (`addAppDomain`).
    pub async fn add_app_domain(
        &self,
        ctx: &Context,
        app: NodeId,
        req: AddAppDomain,
    ) -> Result<AppDomain> {
        super::refuse_share_link(ctx)?;
        let user = crate::actor::require_user_actor(ctx)?;
        let node = self.app_node(ctx, app).await?;
        authz::require(&*self.deps.authz, &*self.deps.nodes, ctx, app, Role::Manage).await?;

        let tenant = self.deps.tenants.find(ctx.tenant).await?;
        if tenant.kind == TenantKind::Team {
            let role = self.deps.tenants.role_of(ctx.tenant, user).await?;
            if !matches!(role, Some(MemberRole::Owner | MemberRole::Admin)) {
                return Err(tenant_admin_required());
            }
        }

        // Server switch and platform admin approval (decision 0006-12, card W-5 item 5).
        if !self.custom_domains_enabled() {
            return Err(custom_domains_not_allowed());
        }
        let approved = self
            .deps
            .store
            .tenant_settings(ctx.tenant)
            .await?
            .is_some_and(|s| s.custom_domains_approved);
        if !approved {
            return Err(custom_domains_not_allowed());
        }

        if node.trashed_at.is_some() {
            return Err(Error::Api(
                ApiError::new(ErrorCode::Conflict, "the app is in the trash")
                    .with_hint("restore the app first (restoreNode)"),
            ));
        }

        let host = normalize_host(&req.host)?;
        if self.deps.config.custom_domains.is_forbidden_host(&host) {
            return Err(host_conflict());
        }

        let now = crate::now();
        let (txt_token, txt_token_hash) = generate_txt_token();
        let new = NewDomain {
            id: Uuid::now_v7(),
            app_node_id: app,
            host,
            txt_token_hash,
            txt_token,
            pending_expires_at: now + time::Duration::days(PENDING_EXPIRY_DAYS),
            created_at: now,
        };
        match self.deps.domains.insert(ctx, new).await? {
            InsertOutcome::Inserted(row) => Ok(domain_view(
                &row,
                &self.deps.config.custom_domains.cname_target,
            )),
            InsertOutcome::ConflictActive => Err(host_conflict()),
            InsertOutcome::ConflictTenantHost => Err(host_in_this_space()),
            InsertOutcome::QuotaExceeded => Err(domain_quota_exceeded()),
        }
    }

    /// Removes a custom domain from `app` (`removeAppDomain`, needs `manage`; agents may remove).
    pub async fn remove_app_domain(
        &self,
        ctx: &Context,
        app: NodeId,
        domain_id: Uuid,
    ) -> Result<()> {
        super::refuse_share_link(ctx)?;
        self.app_node(ctx, app).await?;
        authz::require(&*self.deps.authz, &*self.deps.nodes, ctx, app, Role::Manage).await?;
        let removed = self.deps.domains.remove(ctx, app, domain_id).await?;
        if removed.is_none() {
            return Err(Error::not_found("domain"));
        }
        Ok(())
    }

    /// Returns whether `host` is a verified custom domain eligible for a TLS certificate
    /// (`pending_certificate` or `active`, app not trashed).
    pub async fn custom_domain_tls_known(&self, host: &str) -> Result<bool> {
        if !self.custom_domains_enabled() {
            return Ok(false);
        }
        self.deps.domains.tls_ask_known(host).await
    }

    /// Returns whether `host` is an `active` custom domain of `(tenant, app)`.
    pub async fn is_active_custom_domain(
        &self,
        tenant: TenantId,
        app: NodeId,
        host: &str,
    ) -> Result<bool> {
        if !self.custom_domains_enabled() {
            return Ok(false);
        }
        self.deps
            .domains
            .is_active_for_app(tenant, app, host, crate::now())
            .await
    }

    /// Moves a `pending_certificate` custom domain to `active` when the first HTTPS request
    /// reaches the gateway after Caddy's TLS handshake succeeds, and emits one
    /// `Meter::DomainCertificates` usage event charged to the app.
    pub async fn activate_custom_domain(&self, host: &str) -> Result<Option<(TenantId, NodeId)>> {
        if !self.custom_domains_enabled() {
            return Ok(None);
        }
        let now = crate::now();
        let Some(activated) = self.deps.domains.activate_pending(host, now).await? else {
            return Ok(None);
        };
        let (tenant, app) = (activated.tenant_id, activated.app_node_id);
        if activated.first
            && let Err(e) = self
                .deps
                .usage
                .record(UsageEvent {
                    tenant,
                    app,
                    deployment: None,
                    charged: Charged::App,
                    meter: Meter::DomainCertificates,
                    quantity: 1,
                    at: now,
                })
                .await
        {
            tracing::warn!(
                target: "ruum::apps::domains",
                tenant = %tenant,
                app = %app,
                error = %e,
                "failed to record domain certificate usage event"
            );
        }
        Ok(Some((tenant, app)))
    }

    /// Runs [`Self::verify_domains_once`] now and then every [`VERIFY_EVERY`] (a task of its
    /// own, started by [`AppService::run_sweeper`]).
    pub async fn run_domain_verifier(self: Arc<Self>) {
        let rounds = self.rounds();
        while let Some(round) = rounds.cut(self.verify_domains_once()).await {
            match round {
                Ok(stats) if stats.expired > 0 || stats.verified > 0 || stats.revoked > 0 => {
                    tracing::info!(
                        expired = stats.expired,
                        checked = stats.checked,
                        verified = stats.verified,
                        revoked = stats.revoked,
                        "custom domains verified"
                    );
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "the custom domain verifier failed"),
            }
            if !rounds.pause(VERIFY_EVERY).await {
                return;
            }
        }
    }

    /// Runs one pass of the custom-domain verifier and pending-expiry sweeper:
    /// 1. Expires pending rows (`pending_dns` and `pending_certificate`) past 7 days to `failed`.
    /// 2. Checks due `pending_dns` and daily-due `active` domains using the configured
    ///    [`resolver::DomainResolver`] with bounded concurrency ([`VERIFY_CONCURRENCY`]).
    pub async fn verify_domains_once(&self) -> Result<VerifyStats> {
        self.verify_domains_at(
            crate::now(),
            time::Duration::seconds(PENDING_RECHECK_SECONDS),
            time::Duration::hours(ACTIVE_RECHECK_HOURS),
        )
        .await
    }

    /// Same as [`Self::verify_domains_once`], with explicit clock and recheck intervals for tests.
    pub async fn verify_domains_at(
        &self,
        now: OffsetDateTime,
        pending_recheck: time::Duration,
        active_recheck: time::Duration,
    ) -> Result<VerifyStats> {
        let mut stats = VerifyStats {
            expired: self.deps.domains.expire_pending(now, VERIFY_BATCH).await?,
            ..VerifyStats::default()
        };
        let due = self
            .deps
            .domains
            .due_for_verification(now, pending_recheck, active_recheck, VERIFY_BATCH)
            .await?;
        if due.is_empty() {
            return Ok(stats);
        }
        let resolver = self.domain_resolver();
        let cname_target = self.deps.config.custom_domains.cname_target.clone();
        let store = self.deps.domains.clone();

        let results: Vec<Result<CheckOutcome>> = stream::iter(due)
            .map(|row| {
                let resolver = resolver.clone();
                let cname_target = cname_target.clone();
                let store = store.clone();
                async move {
                    let update = check_one_domain(&*resolver, &row, &cname_target, now).await;
                    let outcome = match &update {
                        Some(CheckUpdate::PendingVerified { .. }) => CheckOutcome::Verified,
                        Some(
                            CheckUpdate::ActiveRevoked { .. }
                            | CheckUpdate::ActiveCnameLost { .. }
                            | CheckUpdate::ActiveUnanswered { .. }
                            | CheckUpdate::CertificateLost { .. },
                        ) => CheckOutcome::Revoked,
                        Some(CheckUpdate::Unreachable { .. }) | None => CheckOutcome::Skipped,
                        Some(_) => CheckOutcome::Checked,
                    };
                    if let Some(u) = update {
                        store.record_check(row.tenant_id, row.id, u).await?;
                    }
                    Ok(outcome)
                }
            })
            .buffer_unordered(VERIFY_CONCURRENCY)
            .collect()
            .await;

        for r in results {
            match r? {
                CheckOutcome::Verified => {
                    stats.checked += 1;
                    stats.verified += 1;
                }
                CheckOutcome::Revoked => {
                    stats.checked += 1;
                    stats.revoked += 1;
                }
                CheckOutcome::Checked => {
                    stats.checked += 1;
                }
                CheckOutcome::Skipped => {}
            }
        }
        Ok(stats)
    }
}

enum CheckOutcome {
    Verified,
    Revoked,
    Checked,
    Skipped,
}

/// The time of a DNS proof: when the answers arrived, never before the round's clock (tests pass
/// a clock in the future). Proofs of one round are ordered by their own answers, not by the start
/// of the round (Kimi re-check of W-5).
fn proof_time(round: OffsetDateTime) -> OffsetDateTime {
    round.max(crate::now())
}

/// Whether the CNAME answer points at the edge: exactly one target, and it is the edge name. A
/// name has at most one CNAME, so an answer with more (a hostile authoritative server can send
/// them) fails closed, also when one of them is the edge (Kimi review of the T-196 fix).
fn cname_points_at(targets: &[String], cname_target: &str) -> bool {
    matches!(targets, [only] if only
        .trim()
        .trim_end_matches('.')
        .eq_ignore_ascii_case(cname_target))
}

/// The outcome of a re-check of an `active` row that got no DNS answer (second review of W-5,
/// T-196): an attempt only, or back to `pending_dns` when the last answered check is
/// [`TXT_MISSING_GRACE_DAYS`] old (or the row never had one).
fn no_answer(row: &DomainRow, now: OffsetDateTime) -> CheckUpdate {
    let answered_before = now - time::Duration::days(TXT_MISSING_GRACE_DAYS);
    if row.last_checked_at.is_none_or(|t| t <= answered_before) {
        CheckUpdate::ActiveUnanswered {
            now,
            answered_before,
            pending_expires_at: now + time::Duration::days(PENDING_EXPIRY_DAYS),
        }
    } else {
        CheckUpdate::Unreachable { now }
    }
}

async fn check_one_domain(
    resolver: &dyn resolver::DomainResolver,
    row: &DomainRow,
    cname_target: &str,
    now: OffsetDateTime,
) -> Option<CheckUpdate> {
    let txt_name = format!("{TXT_PREFIX}{}", row.host);
    match row.state {
        DomainState::PendingCertificate => {
            // Re-check the proof until the first request activates the row; transport errors
            // record only an attempt, and neither `tls_ask` nor activation uses the older proof
            // until a newer answered check sees both records again.
            let (Ok(txts), Ok(cnames)) = (
                resolver.lookup_txt(&txt_name).await,
                resolver.lookup_cname(&row.host).await,
            ) else {
                return Some(CheckUpdate::Unreachable {
                    now: proof_time(now),
                });
            };
            let now = proof_time(now);
            let txt_ok = txts
                .iter()
                .any(|v| txt_token_matches(v, &row.txt_token_hash));
            if txt_ok && cname_points_at(&cnames, cname_target) {
                Some(CheckUpdate::CertificateStillVerified { now })
            } else {
                Some(CheckUpdate::CertificateLost {
                    now,
                    error: format!(
                        "the DNS records are no longer found; check the CNAME to {cname_target} \
                         and the TXT record at {txt_name}"
                    ),
                })
            }
        }
        DomainState::PendingDns => {
            let txt_res = resolver.lookup_txt(&txt_name).await;
            let cname_res = resolver.lookup_cname(&row.host).await;
            let now = proof_time(now);
            let txt_ok = match &txt_res {
                Ok(values) => values
                    .iter()
                    .any(|v| txt_token_matches(v, &row.txt_token_hash)),
                Err(_) => false,
            };
            let cname_ok = match &cname_res {
                Ok(targets) => cname_points_at(targets, cname_target),
                Err(_) => false,
            };
            if txt_ok && cname_ok {
                Some(CheckUpdate::PendingVerified { now })
            } else {
                let err = match (txt_ok, cname_ok) {
                    (false, false) => {
                        format!("waiting for CNAME to {cname_target} and TXT record at {txt_name}")
                    }
                    (false, true) => format!("TXT verification record at {txt_name} not found"),
                    (true, false) => {
                        format!("CNAME record for {} must point to {cname_target}", row.host)
                    }
                    (true, true) => unreachable!(),
                };
                Some(CheckUpdate::PendingStillWaiting { now, error: err })
            }
        }
        DomainState::Active => {
            // Both records (review of W-5, change 1). An NXDOMAIN or empty answer is `Ok(vec![])`
            // and counts as missing. The two queries are independent: a CNAME answer away from
            // the edge revokes at once, whatever the TXT query gave (second review of W-5).
            let txt_res = resolver.lookup_txt(&txt_name).await;
            let cname_res = resolver.lookup_cname(&row.host).await;
            let now = proof_time(now);
            if let Ok(cnames) = &cname_res
                && !cname_points_at(cnames, cname_target)
            {
                return Some(CheckUpdate::ActiveCnameLost {
                    now,
                    pending_expires_at: now + time::Duration::days(PENDING_EXPIRY_DAYS),
                });
            }
            let Ok(values) = txt_res else {
                return Some(no_answer(row, now));
            };
            if cname_res.is_err() {
                return Some(no_answer(row, now));
            }
            let txt_ok = values
                .iter()
                .any(|v| txt_token_matches(v, &row.txt_token_hash));
            if txt_ok {
                Some(CheckUpdate::ActiveVerified { now })
            } else {
                let first_seen = row.txt_missing_since.unwrap_or(now);
                if now - first_seen >= time::Duration::days(TXT_MISSING_GRACE_DAYS) {
                    Some(CheckUpdate::ActiveRevoked {
                        now,
                        pending_expires_at: now + time::Duration::days(PENDING_EXPIRY_DAYS),
                    })
                } else {
                    Some(CheckUpdate::ActiveTxtMissing { now, first_seen })
                }
            }
        }
        DomainState::Failed => None,
    }
}
