//! Tenants (`docs/DESIGN.md`, section 4.1 and 4.3): personal tenants and small teams (decision 7),
//! members, guests, invitations, plans, limits and usage.
//!
//! A private person is a tenant with one member. A user can be a member of many tenants. People
//! from other tenants get access as guests of the owner tenant.

pub mod hold;
pub mod limits;
pub mod mail;
pub mod memory;
pub mod postgres;
pub mod relations;
pub mod rules;

#[cfg(test)]
mod tests;

use crate::actor::{Actor, Context};
use crate::authz::Role;
use crate::error::Result;
use crate::ids::{InvitationId, NodeId, TenantId, UserId};
use crate::paging::{Page, PageRequest};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use time::OffsetDateTime;
use uuid::Uuid;

pub use hold::{LimitHold, VersionGrace};
pub use limits::{
    DatabasePlanLimits, EngineDatabaseLimits, Limits, PlanTable, configure_plans, database_limits,
    plan_limits, tenant_limits,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "tenant_kind", rename_all = "snake_case")]
pub enum TenantKind {
    Personal,
    Team,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "plan", rename_all = "snake_case")]
pub enum Plan {
    Free,
    Personal,
    Team,
}

/// The role of a member in a tenant.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, sqlx::Type,
)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "member_role", rename_all = "snake_case")]
pub enum MemberRole {
    /// A person from another tenant; sees only what is shared with them.
    Guest,
    Member,
    Admin,
    Owner,
}

/// What a tenant allows (section 4.1; `TenantPolicy` in `openapi.yaml`). Serialized into
/// `tenants.settings`; missing keys take the defaults below.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TenantPolicy {
    /// Share links may be made. When it turns off, existing links stop working.
    pub allow_share_links: bool,
    /// Share links may have the role `edit`.
    pub allow_edit_links: bool,
    /// When set, every share link needs an expiry at most this many days ahead.
    pub share_link_max_days: Option<u32>,
    /// Grants and invitations to people outside the tenant are allowed.
    pub allow_guests: bool,
    /// Team tenants: members manage the team tree through the team root, and while this is true
    /// they also have the `share` permission there (the tuple
    /// `tenant:<id>#members_can_share@user:*`, written or deleted when this changes).
    pub members_can_share: bool,
    /// Guests and the agents of guests may create resources that count against this tenant's
    /// plan (`createDatabase`; decision 0004-10). Missing means false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub guests_create_resources: bool,
}

impl Default for TenantPolicy {
    fn default() -> Self {
        Self {
            allow_share_links: true,
            allow_edit_links: false,
            share_link_max_days: None,
            allow_guests: true,
            members_can_share: true,
            guests_create_resources: false,
        }
    }
}

/// A change of the tenant policy: fields that are `None` keep their value.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TenantPolicyChange {
    pub allow_share_links: Option<bool>,
    pub allow_edit_links: Option<bool>,
    #[serde(default, with = "double_option")]
    pub share_link_max_days: Option<Option<u32>>,
    pub allow_guests: Option<bool>,
    pub members_can_share: Option<bool>,
    #[serde(default)]
    pub guests_create_resources: Option<bool>,
}

/// `Option<Option<T>>` for JSON: absent is `None`, `null` is `Some(None)`.
mod double_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer, T: Serialize>(
        v: &Option<Option<T>>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        match v {
            Some(inner) => inner.serialize(s),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
        d: D,
    ) -> Result<Option<Option<T>>, D::Error> {
        Option::<T>::deserialize(d).map(Some)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tenant {
    pub id: TenantId,
    pub name: String,
    pub kind: TenantKind,
    pub plan: Plan,
    /// The data region, for example `hel1`.
    pub region: String,
    pub root_node_id: NodeId,
    pub policy: TenantPolicy,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Member {
    pub tenant_id: TenantId,
    pub user_id: UserId,
    pub email: String,
    pub display_name: String,
    pub role: MemberRole,
    /// What a member may do in the team tree (decision 0003-1). Set if and only if `role` is
    /// `member` (default `manage`); `None` for owners and admins (they always manage) and for
    /// guests (they have only grants).
    pub content_role: Option<Role>,
    #[serde(with = "time::serde::rfc3339")]
    pub joined_at: OffsetDateTime,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Invitation {
    pub id: InvitationId,
    pub tenant_id: TenantId,
    pub email: String,
    pub role: MemberRole,
    /// The content role the person gets as a member (decision 0003-1). Set if and only if
    /// `role` is `member`.
    pub content_role: Option<Role>,
    pub invited_by: Actor,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub accepted_at: Option<OffsetDateTime>,
}

/// The state of an invitation (`InvitationState` in `openapi.yaml`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvitationState {
    /// The token works.
    Pending,
    /// Someone accepted it.
    Accepted,
    /// It was not accepted before `expires_at`.
    Expired,
    /// An admin revoked it.
    Revoked,
}

/// What an invitation is for, before it is accepted (`previewInvitation`, C-9, decision 0003-6).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InvitationPreview {
    pub state: InvitationState,
    /// Present only while the invitation is pending or expired ([`rules::preview_shows_details`]).
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub details: Option<InvitationDetails>,
}

/// The part of [`InvitationPreview`] that only pending and expired invitations show.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InvitationDetails {
    pub tenant_name: String,
    pub tenant_kind: TenantKind,
    /// The inviter's name as the tenant knows it (C-7); `None` when no name is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inviter_display_name: Option<String>,
    pub role: MemberRole,
    pub content_role: Option<Role>,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    /// The invitation's email, masked ([`rules::mask_email`]).
    pub email_masked: String,
}

/// The current usage of a tenant.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Usage {
    pub storage_bytes: i64,
    pub nodes: i64,
    pub agents: u32,
    pub members: u32,
    /// The databases of the tenant (C-21). The tenant stores leave it `None`; `getLimits` fills
    /// it from the databases area.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub databases: Option<DatabaseUsage>,
    /// The use of the tenant's apps in the current month (card I-8). The tenant stores leave it
    /// `None`; `getLimits` fills it from the usage area.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apps: Option<crate::usage::AppUsage>,
}

/// The databases of one engine (`EngineDatabaseUsage`, C-21).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineDatabaseUsage {
    /// The databases of the engine that are not purged, branches not counted.
    pub count: u32,
    /// Their total size, as last measured.
    pub size_bytes: i64,
}

/// The databases of a tenant (`DatabaseUsage`, C-21). Branches count apart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseUsage {
    pub postgres: EngineDatabaseUsage,
    pub sqlite: EngineDatabaseUsage,
    pub branches: u32,
}

/// An owner of a tenant as the platform admin console shows it (card ADMIN-2, backlog P-151).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TenantOwner {
    pub user_id: UserId,
    pub display_name: String,
    /// The owner's primary email, only when a trusted provider verified it (design 4.2), else
    /// `None`. Platform admins see it to tell spaces apart; it is never used to match or merge
    /// accounts, and never logged.
    pub verified_email: Option<String>,
}

/// The owners of a tenant for the platform admin console: how many there are, and the first
/// of them (the earliest to join).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TenantOwners {
    pub count: u32,
    pub first: Vec<TenantOwner>,
}

/// What answers show of a principal (contract need C-7, decision 0003-5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrincipalName {
    /// The current name of a member, guest or agent, or the last name the tenant knew of a
    /// person who left.
    pub display_name: String,
    /// The email of a current member or guest. `None` for agents and for people who left. The
    /// API shows it only to callers who may list the members.
    pub email: Option<String>,
    /// The user an agent acts for. `None` for users.
    pub owner: Option<UserId>,
}

/// How long an invitation stays open.
pub const INVITATION_DAYS: i64 = 14;
/// The visible prefix of invitation tokens.
pub const INVITATION_PREFIX: &str = "ruum_inv_";

/// What the in-memory tenant store asks of the sharing area when a member leaves: remove the
/// user's direct grants in the tenant (`grant.removed` for each) and revoke the share links that
/// the user or the user's agents made there (`share_link.revoked` for each). The actor of these
/// entries is the caller in `ctx`. The Postgres store does the same in SQL, in its own
/// transaction, so it needs no hook.
///
/// It also binds email grants when an invitation is accepted, or when the user signs in with a
/// verified email: the email grants (`addGrant` with an email) to that email become grants to
/// the user.
#[async_trait]
pub trait MemberCleanup: Send + Sync {
    async fn member_removed(&self, ctx: &Context, user: UserId) -> Result<()>;
    /// The grants that wait for `email`, the verified address of a member who is removed, end too
    /// (card PEOPLE). Returns how many.
    async fn end_waiting_grants(&self, ctx: &Context, email: &str) -> Result<usize> {
        let _ = (ctx, email);
        Ok(0)
    }
    async fn invitation_accepted(&self, ctx: &Context, email: &str, user: UserId) -> Result<()> {
        let _ = (ctx, email, user);
        Ok(())
    }
    /// A user signed in with `email` as a verified email of a trusted provider (a new user, or a
    /// new identity linked by that email): bind the email grants of `email` in every tenant to
    /// the user (as the Postgres store does in `bind_email_grants_on_sign_in`), except in a
    /// tenant where the user is not a member or guest and that does not allow guests. The actor
    /// of the journal entries is the user. Returns how many grants were bound.
    async fn verified_email_signed_in(&self, email: &str, user: UserId) -> Result<usize> {
        let _ = (email, user);
        Ok(0)
    }
}

/// Called by the in-memory tenant store when it makes a tenant, so the in-memory node store can
/// hold the root folder (the Postgres store inserts the root row itself, in the same
/// transaction as the tenant).
pub trait RootCreated: Send + Sync {
    fn root_created(&self, tenant: &Tenant, owner: UserId);
}

#[async_trait]
pub trait TenantStore: Send + Sync {
    /// Sets the app role part of `removeMember` (backlog S-43): the apps area registers it, so
    /// a store that runs it through a hook (the in-memory store) deletes the removed user's app
    /// role grants and their tuples. The Postgres store deletes them in its own transaction and
    /// ignores the hook (the default). A later call replaces the hook.
    fn set_app_role_cleanup(&self, hook: std::sync::Arc<dyn MemberCleanup>) {
        let _ = hook;
    }
    /// Memory removes the visitor's day keys in the member-removal path.
    /// PostgreSQL enqueues this work in the membership transaction.
    fn set_raw_copy_cleanup(&self, _hook: std::sync::Arc<dyn MemberCleanup>) {}
    /// Memory takes a removed member out of the stored app events (card R-6b3). PostgreSQL has a
    /// trigger on `memberships` for this (migration 0102).
    fn set_event_cleanup(&self, _hook: std::sync::Arc<dyn MemberCleanup>) {}

    /// The tenants where the user is a member or guest, with the user's role.
    async fn list_for_user(&self, user: UserId) -> Result<Vec<(Tenant, MemberRole)>>;
    /// Makes a team tenant on the `team` plan; the creator becomes the owner. Users only.
    async fn create_team(&self, actor: &Actor, name: String) -> Result<Tenant>;
    /// The tenant of `ctx`. Members and guests (and agents of members and guests).
    async fn get(&self, ctx: &Context) -> Result<Tenant>;
    /// A system lookup of a tenant without an access check, for authentication and for the
    /// policy checks of other areas (for example the sharing area reads `policy`).
    async fn find(&self, tenant: TenantId) -> Result<Tenant>;
    /// A system listing of every tenant without an access check, for the platform admin console
    /// only (`crate::admin`, card ADMIN-1): at most `limit` tenants with an ID after `after`, in
    /// ID order (the order of creation). The default lists none.
    async fn list_all(&self, after: Option<TenantId>, limit: u32) -> Result<Vec<Tenant>> {
        let _ = (after, limit);
        Ok(Vec::new())
    }
    /// A system lookup of the owners of each of `tenants`, for the platform admin console only
    /// (`crate::admin`, card ADMIN-2): the number of owners and the first `limit` of them, the
    /// earliest to join first. A deleted user is neither listed nor counted. A tenant without
    /// owners is missing from the map. The default knows none.
    async fn owners_of(
        &self,
        tenants: &[TenantId],
        limit: u32,
    ) -> Result<HashMap<TenantId, TenantOwners>> {
        let _ = (tenants, limit);
        Ok(HashMap::new())
    }
    /// Renames the tenant and changes its policy. Users only; needs `admin`.
    async fn update(
        &self,
        ctx: &Context,
        name: Option<String>,
        policy: Option<TenantPolicyChange>,
    ) -> Result<Tenant>;
    /// The members of the tenant (owners, admins and members; not guests), at least 1: the
    /// multiplier of the team plan limits ([`tenant_limits`]). A system lookup for the plan
    /// checks of other areas (`createDatabase`). The default answers 1.
    async fn member_count(&self, tenant: TenantId) -> Result<u32> {
        let _ = tenant;
        Ok(1)
    }
    /// The role of a user in the tenant, or `None`. A system lookup.
    async fn role_of(&self, tenant: TenantId, user: UserId) -> Result<Option<MemberRole>>;
    /// Since when the user is a member, admin or owner of the tenant (not a guest): the join or
    /// the last change of the role, whichever is newer (`memberships.updated_at`). `None` for a
    /// guest or a stranger. A system lookup for the changes feed (decision 0002-6): access through
    /// the membership counts only from this time. A change between member, admin and owner also
    /// moves the time, so the answer is never too early. The default answers `None`.
    async fn member_since(&self, tenant: TenantId, user: UserId) -> Result<Option<OffsetDateTime>> {
        let _ = (tenant, user);
        Ok(None)
    }
    /// Since when the user manages the team tree through the membership: an owner or admin, or
    /// a member with the content role `manage` (decision 0003-1). The time is
    /// `memberships.updated_at`, which every change of `role` or `content_role` moves, so the
    /// answer is never too early. `None` for a member with a lower content role, a guest or a
    /// stranger. A system lookup for rule (b) of the changes feed (decision 0002-6: only a
    /// member who could restore a node counts). The default answers `None`.
    async fn manager_since(
        &self,
        tenant: TenantId,
        user: UserId,
    ) -> Result<Option<OffsetDateTime>> {
        let _ = (tenant, user);
        Ok(None)
    }
    /// The role and the content role of a user in the tenant, or `None`. A system lookup for the
    /// rules of other areas (the tag rules). The default answers `None`.
    async fn access_of(
        &self,
        tenant: TenantId,
        user: UserId,
    ) -> Result<Option<(MemberRole, Option<Role>)>> {
        let _ = (tenant, user);
        Ok(None)
    }
    /// Whether `email` is the verified email of a member, admin or owner (not a guest) of the
    /// tenant, case-insensitive. A system lookup for the `allow_guests` policy of email grants
    /// (decision 0002-1). The default answers `false`, which refuses the grant.
    async fn is_verified_member_email(&self, tenant: TenantId, email: &str) -> Result<bool> {
        let _ = (tenant, email);
        Ok(false)
    }
    /// The person of the tenant (member, admin, owner or guest) whose verified email is
    /// `email`, case-insensitive (decision 0003-2 (a)). A system lookup in this tenant only;
    /// `addGrant` calls it only for callers who may list the members anyway. The default knows
    /// nobody.
    async fn verified_person(&self, tenant: TenantId, email: &str) -> Result<Option<UserId>> {
        let _ = (tenant, email);
        Ok(None)
    }
    /// Whether `user` holds the address `email` now: verified, and still theirs at the provider.
    /// The in-memory binds ask under the limit lock; the Postgres stores read it in SQL. The
    /// default says no, so nothing binds.
    async fn holds_address(&self, user: UserId, email: &str) -> Result<bool> {
        let _ = (user, email);
        Ok(false)
    }
    /// When `user` last left the tenant or was removed, if ever. What waited for their address
    /// before that never binds to them: the removal ends it, or could not know that the address
    /// is theirs (card PEOPLE; Kimi PEOPLE-R3-1). The default knows of no removal; the Postgres
    /// stores read it in SQL.
    async fn left_at(&self, tenant: TenantId, user: UserId) -> Result<Option<OffsetDateTime>> {
        let _ = (tenant, user);
        Ok(None)
    }
    /// Makes `user` a guest of the tenant because an email grant bound to them (decision
    /// 0003-2 (c)): the membership, its tuples and the audit row `member.added` with
    /// `data` (`via: email_grant`, the grant IDs and their creators). The caller has checked
    /// that the user is not in the tenant and that the policy allows guests. Only the in-memory
    /// store needs it (the Postgres store does it in the transaction of the bind); the default
    /// does nothing.
    async fn add_guest_from_email_grant(
        &self,
        tenant: TenantId,
        user: UserId,
        data: serde_json::Value,
    ) -> Result<()> {
        let _ = (tenant, user, data);
        Ok(())
    }
    /// Records `email_grants.bound` for `user` in `tenant`. Only the in-memory store needs it
    /// (the Postgres store writes the audit row in the transaction of the bind); the default
    /// does nothing.
    async fn record_email_grants_bound(
        &self,
        tenant: TenantId,
        user: UserId,
        data: serde_json::Value,
    ) -> Result<()> {
        let _ = (tenant, user, data);
        Ok(())
    }
    /// The names of `ids` in the tenant, for the names in answers (C-7, decision 0003-5). A
    /// lookup in this tenant only, with no access check: the API calls it only for principals
    /// that an answer it may send already names. In this order: current members and guests
    /// (their current name, from `users`), agents of the tenant (their name), then the
    /// tenant's snapshot of people who left (`principal_names`). Principals with none of these
    /// (unknown IDs, share-link bearers, other tenants' principals) are not in the map. The
    /// default knows no names.
    async fn principal_names(
        &self,
        tenant: TenantId,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, PrincipalName>> {
        let _ = (tenant, ids);
        Ok(HashMap::new())
    }
    /// Members and guests, in the order they joined. Needs the tenant role `member`.
    async fn list_members(&self, ctx: &Context, page: PageRequest) -> Result<Page<Member>>;
    /// Changes the role of a member, keeping the content role of a member who stays a member.
    /// See [`TenantStore::update_member`].
    async fn set_member_role(
        &self,
        ctx: &Context,
        user: UserId,
        role: MemberRole,
    ) -> Result<Member> {
        self.update_member(ctx, user, role, None).await
    }
    /// Changes the role and the content role of a member (`updateMember`). Users only; needs
    /// `admin`; only an owner makes or removes owners; a tenant keeps at least one owner
    /// (`conflict`). The content role (decision 0003-1, [`rules::content_role_after`]): given
    /// only when the new role is `member` (else `validation_failed`); a member who stays a
    /// member keeps their content role when none is given; a person who becomes a member gets
    /// the given one, else `manage`; any other role has none. Every change of the role or the
    /// content role moves `memberships.updated_at` and writes the tuples of the change. A
    /// person who becomes a guest and owns more live agents than a guest may is `409 conflict`
    /// with the hint `guest_agents_over_limit` ([`rules::check_guest_agents`]). A downward change
    /// of role or content role records `role_lowered_at` and ends open invitations in the tenant
    /// to the member's verified email that would give more than the new role
    /// (`waiting_invitations_ended` in the audit entry; card INV-ROLE).
    async fn update_member(
        &self,
        ctx: &Context,
        user: UserId,
        role: MemberRole,
        content_role: Option<Role>,
    ) -> Result<Member>;
    /// Removes a member. Users only; needs `admin`, or the member removes themselves; the last
    /// owner cannot leave (`conflict`). In one transaction it also removes the user's direct
    /// grants in this tenant, revokes the share links that the user or the user's agents made
    /// here, disables the user's agents (`owner_left`), ends their OAuth grants and revokes their
    /// app passwords for the tenant (section 3.4; `removeMember` in `openapi.yaml`). Grants and
    /// member links the user made for others stay.
    async fn remove_member(&self, ctx: &Context, user: UserId) -> Result<()>;
    /// Invites a person by email with the default content role. See [`TenantStore::invite_as`].
    async fn invite(
        &self,
        ctx: &Context,
        email: String,
        role: MemberRole,
        message: Option<String>,
    ) -> Result<(Invitation, String)> {
        self.invite_as(ctx, email, role, None, message).await
    }
    /// Invites a person by email and sends the email (`createInvitation`). Users only; needs
    /// `admin`. `content_role` is allowed only with the role `member` (else
    /// `validation_failed`) and defaults to `manage` (decision 0003-1). Returns the invitation
    /// and its secret token (in the email only).
    async fn invite_as(
        &self,
        ctx: &Context,
        email: String,
        role: MemberRole,
        content_role: Option<Role>,
        message: Option<String>,
    ) -> Result<(Invitation, String)>;
    /// The open invitations, newest first. Users only; needs `admin`.
    async fn list_invitations(&self, ctx: &Context, page: PageRequest) -> Result<Page<Invitation>>;
    async fn revoke_invitation(&self, ctx: &Context, id: InvitationId) -> Result<()>;
    /// Accepts an invitation by its secret token, for the signed-in user. A user who is already a
    /// member keeps the higher of the two roles, and the higher of the two content roles
    /// (acceptance never lowers rights; [`rules::accepted_content_role`]). The content role and
    /// its tuple are written in the same transaction as the role. An invitation made at or before
    /// the member's last downward change of role or content role is refused with `not_found` when
    /// it would raise their role or content role (card INV-ROLE).
    async fn accept_invitation(&self, actor: &Actor, token: &str) -> Result<Member>;
    /// What the invitation of a token is for (`previewInvitation`, C-9, decision 0003-6). No
    /// caller: the token is the credential, and nothing changes. A revoked or accepted
    /// invitation shows only its state. An unknown token, or one whose invitation ended more
    /// than [`crate::mailing::outbox::KEEP_DAYS`] days ago, is `not_found`.
    async fn preview_invitation(&self, token: &str) -> Result<InvitationPreview>;
    /// The current usage. Needs the tenant role `member`.
    async fn usage(&self, ctx: &Context) -> Result<Usage>;
    /// The current usage of `tenant` without an access check (`databases` stays `None`), for
    /// the plan change of the platform admin console (`crate::admin`, card PLAN-ADMIN) and for
    /// the free storage of a WebDAV upload, also a guest's (card APIFIX). Never show it to a
    /// caller who may not read `usage`.
    /// `storage_bytes` is the bytes of files (the in-memory store, for unit tests, counts none,
    /// as its `usage` does); the caller adds the objects of static sites.
    /// The default refuses (`501`), so a store without it can never let a smaller plan pass
    /// its check.
    async fn usage_of(&self, tenant: TenantId) -> Result<Usage> {
        let _ = tenant;
        Err(crate::error::Error::not_implemented(
            "the usage of a tenant",
        ))
    }
    /// The most live agents that one guest of `tenant` owns (0 without guests), without an
    /// access check, for the plan change of the platform admin console only. Each guest has a
    /// limit of their own (`agents::guest_agent_limit`), apart from the tenant's agent limit
    /// that [`Usage::agents`] counts, so a smaller plan checks it too (Kimi re-check of
    /// PLAN-2 on the run 38 main, finding 1). The caller holds the limit lock: a guest's
    /// registration and re-enable take it too. The default refuses (`501`), so a store
    /// without it can never let a smaller plan pass its check.
    async fn most_guest_agents(&self, tenant: TenantId) -> Result<u32> {
        let _ = tenant;
        Err(crate::error::Error::not_implemented(
            "the agents of the guests of a tenant",
        ))
    }
    /// Takes the limit lock of `tenant` (card PLAN-2, [`hold`]): the tenant row locked
    /// `for no key update` in a transaction of its own (Postgres), or the tenant's async mutex
    /// (in memory), with the plan read under it. Every operation that adds to a counted item
    /// and writes through more than one store (apps, databases, branches) holds it from its
    /// count to its write; the plan change holds it from its counts to its write. Waits at most
    /// [`hold::LIMIT_LOCK_WAIT`], then `409` ([`hold::limits_busy`], `Retry-After`). `404` for
    /// an unknown tenant. The default refuses (`501`), so a store without it never lets a
    /// counted write pass unlocked.
    async fn hold_limits(&self, tenant: TenantId) -> Result<LimitHold> {
        let _ = tenant;
        Err(crate::error::Error::not_implemented(
            "the limit lock of a tenant",
        ))
    }
    /// Checks that `hold` (of this store) still holds the limit lock, just before the holder
    /// commits the counted write in another transaction (card LIMITS-3; Kimi review of
    /// LIMITS-3, finding 1). Postgres ends a hold whose connection sat idle for
    /// `LIMIT_HOLD_IDLE` and frees the row: then another change may have counted and written
    /// meanwhile, and the holder must not commit (`409` [`hold::limits_busy`], retryable). A
    /// check that passes also restarts the idle time of the hold, so the commit right after it
    /// runs under the lock. The default (the in-memory store: its hold does not end by
    /// itself) passes.
    async fn confirm_limits(&self, hold: &mut LimitHold) -> Result<()> {
        let _ = hold;
        Ok(())
    }
    /// The grace period of version history of `tenant` (card PLAN-2, T-316): set by a plan
    /// change that lowered a version limit; `None` when none was ever set. The caller checks
    /// whether it still holds ([`VersionGrace::widen`]). The default has none.
    async fn version_grace(&self, tenant: TenantId) -> Result<Option<VersionGrace>> {
        let _ = tenant;
        Ok(None)
    }
    /// Sets the plan of `hold.tenant` (= `ctx.tenant`) to `plan`, for the platform admin
    /// console only (`crate::admin`, cards PLAN-ADMIN and PLAN-2). No access check: the caller
    /// checked the platform admin. The write runs under the limit lock of `hold` (in its
    /// transaction for Postgres), so no count changed since the caller read it and the plan is
    /// still `hold.plan`; a store that finds another plan answers `409 conflict` with the hint
    /// `plan_changed` and changes nothing. `grace`, when set, becomes the tenant's grace period
    /// of version history. `entry` goes into the tenant's audit log, with `before` and `after`
    /// (the plans) added to its data, in the same transaction as the change. The hold ends with
    /// the call. The default refuses (`501`).
    async fn set_plan_audited(
        &self,
        ctx: &Context,
        hold: LimitHold,
        plan: Plan,
        grace: Option<VersionGrace>,
        entry: crate::audit::NewAuditEntry,
    ) -> Result<Tenant> {
        let _ = (ctx, hold, plan, grace, entry);
        Err(crate::error::Error::not_implemented("the plan change"))
    }
}

/// `409 conflict`, hint `plan_changed`: the plan changed between the check and the write of a
/// plan change (`TenantStore::set_plan_audited`).
pub fn plan_changed() -> crate::error::Error {
    crate::error::Error::Api(
        crate::error::ApiError::new(
            crate::error::ErrorCode::Conflict,
            "the plan of the space changed during this change",
        )
        .with_hint("plan_changed"),
    )
}

/// Adds the plans before and after a plan change to the data of its audit entry.
pub fn with_plans(
    mut entry: crate::audit::NewAuditEntry,
    before: Plan,
    after: Plan,
) -> crate::audit::NewAuditEntry {
    if let Some(d) = entry.data.as_object_mut() {
        d.insert("before".into(), serde_json::json!(before));
        d.insert("after".into(), serde_json::json!(after));
    }
    entry
}
