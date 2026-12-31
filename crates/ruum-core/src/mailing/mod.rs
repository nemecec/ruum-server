//! Share and invitation emails (decision 0003-3, contract need C-13) and the rate counters of
//! decision 0003-2 and 0003-3.
//!
//! - [`outbox`]: the Postgres mail outbox. A change (a grant with `notify`, an invitation)
//!   writes a row in its own transaction; the worker sends it after the commit, retries, gives
//!   up after 24 hours, and cleans up old rows. The in-memory stores send at once instead (as
//!   they write relationships straight to the engine).
//! - [`rate`]: fixed-window counters, in Postgres (`rate_counters`, shared by every server
//!   process) and in memory.
//!
//! The mail templates and the mailer are in [`crate::tenants::mail`].

pub mod outbox;
pub mod rate;

use crate::authz::Role;
use crate::tenants::MemberRole;
use crate::tenants::mail::{
    self, IdentityLinkedMail, InvitationMail, Mail, RevealRequestMail, ShareMail,
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// The fields of a share mail, without the link (the worker adds it from its public URL).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareFields {
    pub sharer: String,
    pub item: String,
    pub folder: bool,
    pub role: Role,
    #[serde(default)]
    pub message: Option<String>,
    pub email_grant: bool,
    #[serde(default)]
    pub reply_to: Option<String>,
}

impl ShareFields {
    /// The mail to `to` for the item `node` of `tenant`.
    pub fn render(&self, to: &str, public_url: &str, tenant: uuid::Uuid, node: uuid::Uuid) -> Mail {
        let link = mail::item_link(public_url, tenant, node, self.folder);
        mail::share_mail(&ShareMail {
            to,
            sharer: &self.sharer,
            item: &self.item,
            folder: self.folder,
            role: self.role,
            message: self.message.as_deref(),
            link: &link,
            email_grant: self.email_grant,
            reply_to: self.reply_to.as_deref(),
        })
    }
}

/// The fields of an invitation mail, without the link (the worker mints the token).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitationFields {
    pub space: String,
    pub inviter: String,
    pub role: MemberRole,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    #[serde(default)]
    pub message: Option<String>,
    /// The space is a personal space (card ADMIN-2): its name is the owner's plain name, so the
    /// mail names the kind. Missing in mails queued by an older release (`false`).
    #[serde(default)]
    pub personal: bool,
}

impl InvitationFields {
    pub fn render(&self, to: &str, accept_url: &str) -> Mail {
        mail::invitation_mail(&InvitationMail {
            to,
            space: &self.space,
            personal: self.personal,
            inviter: &self.inviter,
            role: self.role,
            expires_at: self.expires_at,
            accept_url,
            message: self.message.as_deref(),
        })
    }
}

/// The fields of an issue reveal-request email (card X-2): names the app, the requested field
/// names, and the reason as untrusted text. Never carries values or receipt tokens.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueRevealFields {
    pub app_name: String,
    pub fields: Vec<String>,
    pub reason: String,
}

impl IssueRevealFields {
    pub fn render(&self, to: &str) -> Mail {
        mail::reveal_request_mail(&RevealRequestMail {
            to,
            app_name: &self.app_name,
            fields: &self.fields,
            reason: &self.reason,
        })
    }
}

/// The fields of the notice that an identity was linked to an account (card MAIL-1, AUTH-1, A-34).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityLinkedFields {
    /// The verified address that the account and the new identity share.
    pub account_email: String,
    #[serde(with = "time::serde::rfc3339")]
    pub linked_at: OffsetDateTime,
    /// True when the user explicitly linked the identity from account settings (card A-34).
    /// Missing in rows queued by an earlier release (`false`).
    #[serde(default)]
    pub explicit: bool,
}

impl IdentityLinkedFields {
    pub fn render(&self, to: &str, public_url: &str) -> Mail {
        mail::identity_linked_mail(&IdentityLinkedMail {
            to,
            account_email: &self.account_email,
            linked_at: self.linked_at,
            account_url: &format!("{}/account", public_url.trim_end_matches('/')),
            explicit: self.explicit,
        })
    }
}

/// The fields of the notice that a sign-in identity was removed from an account (card A-34).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityRemovedFields {
    #[serde(with = "time::serde::rfc3339")]
    pub removed_at: OffsetDateTime,
}

impl IdentityRemovedFields {
    pub fn render(&self, to: &str, public_url: &str) -> Mail {
        mail::identity_removed_mail(
            to,
            self.removed_at,
            &format!("{}/account", public_url.trim_end_matches('/')),
        )
    }
}

/// The fields of the notice that the address of a known identity changed (card MAIL-1, AUTH-1).
/// They do not hold the new address: an address of until now can belong to another person.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityEmailChangedFields {
    #[serde(with = "time::serde::rfc3339")]
    pub changed_at: OffsetDateTime,
}

impl IdentityEmailChangedFields {
    pub fn render(&self, to: &str, public_url: &str) -> Mail {
        mail::identity_email_changed_mail(
            to,
            self.changed_at,
            &format!("{}/account", public_url.trim_end_matches('/')),
        )
    }
}

/// `addGrant` calls per caller user (agents count against their user) and tenant, per window
/// (decision 0003-2).
pub const ADD_GRANT_PER_USER: i64 = 60;
/// `addGrant` calls per tenant, per window.
pub const ADD_GRANT_PER_TENANT: i64 = 600;
/// The window of the `addGrant` limits: 10 minutes.
pub const ADD_GRANT_WINDOW_SECONDS: i64 = 600;
/// Share mails per sharing user and tenant, per window (decision 0003-3).
pub const SHARE_MAIL_PER_USER: i64 = 50;
/// Share mails per tenant, per window.
pub const SHARE_MAIL_PER_TENANT: i64 = 500;
/// The window of the share mail limits: one hour.
pub const SHARE_MAIL_WINDOW_SECONDS: i64 = 3600;
/// At most one share mail per recipient and node in this time.
pub const SHARE_MAIL_REPEAT_SECONDS: i64 = 600;
/// Identity link starts per user per window (card A-34).
pub const IDENTITY_LINK_PER_USER: i64 = 10;
/// Identity removals per user per window (card A-34).
pub const IDENTITY_REMOVE_PER_USER: i64 = 10;
/// The window of the identity link and removal limits: 10 minutes.
pub const IDENTITY_CHANGE_WINDOW_SECONDS: i64 = 600;

/// The counter keys.
pub fn add_grant_user_key(user: uuid::Uuid) -> String {
    format!("add_grant:user:{user}")
}
pub const ADD_GRANT_TENANT_KEY: &str = "add_grant:tenant";
pub fn share_mail_user_key(user: uuid::Uuid) -> String {
    format!("share_mail:user:{user}")
}
pub const SHARE_MAIL_TENANT_KEY: &str = "share_mail:tenant";
pub fn identity_link_user_key(user: uuid::Uuid) -> String {
    format!("identity_link:user:{user}")
}
pub fn identity_remove_user_key(user: uuid::Uuid) -> String {
    format!("identity_remove:user:{user}")
}

/// Reveal requests per asking person and tenant, per window: the limits of the share mails.
pub const REVEAL_REQUEST_PER_USER: i64 = SHARE_MAIL_PER_USER;
/// Reveal requests per tenant, per window.
pub const REVEAL_REQUEST_PER_TENANT: i64 = SHARE_MAIL_PER_TENANT;
/// The window of the reveal request limits.
pub const REVEAL_REQUEST_WINDOW_SECONDS: i64 = SHARE_MAIL_WINDOW_SECONDS;
pub fn reveal_request_user_key(user: uuid::Uuid) -> String {
    format!("reveal_request:user:{user}")
}
pub const REVEAL_REQUEST_TENANT_KEY: &str = "reveal_request:tenant";

/// The answer of a reveal request over the limit.
pub fn reveal_request_rate_limited() -> crate::error::Error {
    crate::error::Error::Api(
        crate::error::ApiError::new(
            crate::error::ErrorCode::RateLimited,
            "too many reveal requests in a short time",
        )
        .with_hint(format!(
            "at most {REVEAL_REQUEST_PER_USER} reveal requests per person and \
             {REVEAL_REQUEST_PER_TENANT} per space in an hour; wait and try again"
        )),
    )
}

/// The answer of a refused `addGrant` over the limit.
pub fn add_grant_rate_limited() -> crate::error::Error {
    crate::error::Error::Api(
        crate::error::ApiError::new(
            crate::error::ErrorCode::RateLimited,
            "too many grants in a short time",
        )
        .with_hint(format!(
            "at most {ADD_GRANT_PER_USER} addGrant calls per person and {ADD_GRANT_PER_TENANT} per \
             space in 10 minutes; wait and try again"
        )),
    )
}

/// The answer of a refused identity link or removal over the per-user limit (card A-34).
pub fn identity_change_rate_limited() -> crate::error::Error {
    crate::error::Error::Api(
        crate::error::ApiError::new(
            crate::error::ErrorCode::RateLimited,
            "too many sign-in method changes in a short time",
        )
        .with_hint("wait a few minutes and try again"),
    )
}
