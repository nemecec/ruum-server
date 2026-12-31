//! In-memory tenant store, for unit tests. It shares the state of the area with the identity
//! and agent stores ([`MemoryArea`]).

use super::rules::{
    accepted_content_role, accepted_role, apply_policy, caller_user, check_guest_agents,
    check_member_limit, check_removal, check_role_change, content_role_after,
    invitation_content_role, require_role,
};
use super::*;
use crate::actor::{PrincipalKind, require_user_actor};
use crate::agents::DisabledReason;
use crate::error::{Error, ErrorCode};
use crate::identity::memory::{InvitationRow, MembershipRow, MemoryArea, page_of};
use crate::identity::{check_email, check_name, same_email, secret};
use crate::ids::AgentId;
use std::collections::HashMap;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone, Default)]
pub struct MemoryTenantStore {
    area: Arc<MemoryArea>,
    raw_cleanup: Arc<std::sync::RwLock<Option<Arc<dyn MemberCleanup>>>>,
    event_cleanup: Arc<std::sync::RwLock<Option<Arc<dyn MemberCleanup>>>>,
    /// Serializes plan changes (`set_plan_audited`): the change and its audit entry are one
    /// unit, as the Postgres transaction is (Kimi review of PLAN-ADMIN, finding 4).
    plan_changes: Arc<tokio::sync::Mutex<()>>,
}

impl MemoryTenantStore {
    pub fn new(area: Arc<MemoryArea>) -> Self {
        Self {
            area,
            raw_cleanup: Default::default(),
            event_cleanup: Default::default(),
            plan_changes: Default::default(),
        }
    }

    fn member(&self, t: TenantId, u: UserId) -> Option<Member> {
        let st = self.area.lock();
        let m = st.memberships.get(&(t, u))?;
        let user = st.users.get(&u)?;
        Some(Member {
            tenant_id: t,
            user_id: u,
            email: user.user.email.clone(),
            display_name: user.user.display_name.clone(),
            role: m.role,
            content_role: m.content_role,
            joined_at: m.joined_at,
        })
    }
}

#[async_trait]
impl TenantStore for MemoryTenantStore {
    fn set_raw_copy_cleanup(&self, hook: Arc<dyn MemberCleanup>) {
        *self.raw_cleanup.write().expect("raw cleanup") = Some(hook);
    }

    fn set_event_cleanup(&self, hook: Arc<dyn MemberCleanup>) {
        *self.event_cleanup.write().expect("event cleanup") = Some(hook);
    }

    fn set_app_role_cleanup(&self, hook: Arc<dyn MemberCleanup>) {
        self.area.set_role_cleanup(hook);
    }

    async fn list_for_user(&self, user: UserId) -> Result<Vec<(Tenant, MemberRole)>> {
        let st = self.area.lock();
        let mut v: Vec<(u64, Tenant, MemberRole)> = st
            .memberships
            .iter()
            .filter(|((_, u), _)| *u == user)
            .filter_map(|((t, _), m)| st.tenants.get(t).map(|t| (m.order, t.clone(), m.role)))
            .collect();
        v.sort_by_key(|(o, _, _)| *o);
        Ok(v.into_iter().map(|(_, t, r)| (t, r)).collect())
    }

    async fn create_team(&self, actor: &Actor, name: String) -> Result<Tenant> {
        if !actor.is_user() {
            return Err(Error::user_required());
        }
        let owner = UserId(actor.actor.id.0);
        let name = check_name("the tenant name", &name, 100)?;
        let (tenant, tuples) = {
            let mut st = self.area.lock();
            if !st.users.contains_key(&owner) {
                return Err(Error::not_found("user"));
            }
            MemoryArea::insert_tenant(&mut st, TenantKind::Team, Plan::Team, name, owner)
        };
        crate::identity::idempotency::store_committed();
        self.area.relate(tuples).await?;
        if let Some(hook) = self.area.root_hook() {
            hook.root_created(&tenant, owner);
        }
        let ctx = Context {
            tenant: tenant.id,
            actor: *actor,
            scope: None,
            idempotency_key: None,
        };
        self.area
            .audit(
                &ctx,
                "tenant.created",
                "tenant",
                tenant.id,
                serde_json::json!({ "name": tenant.name }),
            )
            .await?;
        Ok(tenant)
    }

    async fn get(&self, ctx: &Context) -> Result<Tenant> {
        let user = caller_user(ctx)?;
        let st = self.area.lock();
        require_role(st.role_of(ctx.tenant, user), MemberRole::Guest)?;
        st.tenants
            .get(&ctx.tenant)
            .cloned()
            .ok_or_else(|| Error::not_found("tenant"))
    }

    async fn find(&self, tenant: TenantId) -> Result<Tenant> {
        self.area
            .lock()
            .tenants
            .get(&tenant)
            .cloned()
            .ok_or_else(|| Error::not_found("tenant"))
    }

    async fn list_all(&self, after: Option<TenantId>, limit: u32) -> Result<Vec<Tenant>> {
        let mut v: Vec<Tenant> = self
            .area
            .lock()
            .tenants
            .values()
            .filter(|t| after.is_none_or(|a| t.id.0 > a.0))
            .cloned()
            .collect();
        v.sort_by_key(|t| t.id.0);
        v.truncate(limit as usize);
        Ok(v)
    }

    async fn owners_of(
        &self,
        tenants: &[TenantId],
        limit: u32,
    ) -> Result<HashMap<TenantId, TenantOwners>> {
        let st = self.area.lock();
        let mut out = HashMap::new();
        for t in tenants {
            // Only owners whose user exists are listed and counted (the memory store has no
            // deleted users; a missing one counts as deleted).
            let mut owners: Vec<_> = st
                .memberships
                .iter()
                .filter(|((tt, _), m)| tt == t && m.role == MemberRole::Owner)
                .filter_map(|((_, u), m)| st.users.get(u).map(|r| (u, m, r)))
                .collect();
            if owners.is_empty() {
                continue;
            }
            owners.sort_by_key(|(u, m, _)| (m.joined_at, m.order, u.0));
            let first = owners
                .iter()
                .take(limit as usize)
                .map(|(_, _, r)| TenantOwner {
                    user_id: r.user.id,
                    display_name: r.user.display_name.clone(),
                    verified_email: r.user.email_verified.then(|| r.user.email.clone()),
                })
                .collect();
            out.insert(
                *t,
                TenantOwners {
                    count: owners.len() as u32,
                    first,
                },
            );
        }
        Ok(out)
    }

    async fn update(
        &self,
        ctx: &Context,
        name: Option<String>,
        policy: Option<TenantPolicyChange>,
    ) -> Result<Tenant> {
        let user = require_user_actor(ctx)?;
        let name = name
            .map(|n| check_name("the tenant name", &n, 100))
            .transpose()?;
        let _limits = self.area.hold_limits(ctx.tenant).await;
        let (tenant, tuples) = {
            let mut st = self.area.lock();
            require_role(st.role_of(ctx.tenant, user), MemberRole::Admin)?;
            let t = st
                .tenants
                .get_mut(&ctx.tenant)
                .ok_or_else(|| Error::not_found("tenant"))?;
            let mut tuples = Vec::new();
            if let Some(change) = &policy {
                let new = apply_policy(&t.policy, change)?;
                if t.kind == TenantKind::Team && new.members_can_share != t.policy.members_can_share
                {
                    tuples = relations::members_can_share(t.id, new.members_can_share);
                }
                t.policy = new;
            }
            if let Some(n) = name {
                t.name = n;
            }
            (t.clone(), tuples)
        };
        crate::identity::idempotency::store_committed();
        self.area.relate(tuples).await?;
        self.area
            .audit(
                ctx,
                "tenant.updated",
                "tenant",
                tenant.id,
                serde_json::json!({ "name": tenant.name, "policy": tenant.policy }),
            )
            .await?;
        Ok(tenant)
    }

    async fn role_of(&self, tenant: TenantId, user: UserId) -> Result<Option<MemberRole>> {
        Ok(self.area.lock().role_of(tenant, user))
    }

    async fn member_count(&self, tenant: TenantId) -> Result<u32> {
        Ok(self.area.lock().member_count(tenant).max(1))
    }

    async fn member_since(&self, tenant: TenantId, user: UserId) -> Result<Option<OffsetDateTime>> {
        let st = self.area.lock();
        Ok(st
            .memberships
            .get(&(tenant, user))
            .filter(|m| m.role != MemberRole::Guest)
            .map(|m| m.role_since))
    }

    async fn manager_since(
        &self,
        tenant: TenantId,
        user: UserId,
    ) -> Result<Option<OffsetDateTime>> {
        let st = self.area.lock();
        Ok(st
            .memberships
            .get(&(tenant, user))
            .filter(|m| match m.role {
                MemberRole::Owner | MemberRole::Admin => true,
                MemberRole::Member => m.content_role == Some(crate::authz::Role::Manage),
                MemberRole::Guest => false,
            })
            .map(|m| m.role_since))
    }

    async fn access_of(
        &self,
        tenant: TenantId,
        user: UserId,
    ) -> Result<Option<(MemberRole, Option<crate::authz::Role>)>> {
        let st = self.area.lock();
        Ok(st
            .memberships
            .get(&(tenant, user))
            .map(|m| (m.role, m.content_role)))
    }

    async fn is_verified_member_email(&self, tenant: TenantId, email: &str) -> Result<bool> {
        let st = self.area.lock();
        Ok(st.memberships.iter().any(|((t, u), m)| {
            *t == tenant
                && m.role != MemberRole::Guest
                && st.address_of(*u).is_some_and(|e| same_email(&e, email))
        }))
    }

    async fn verified_person(&self, tenant: TenantId, email: &str) -> Result<Option<UserId>> {
        let st = self.area.lock();
        Ok(st
            .memberships
            .keys()
            .filter(|(t, _)| *t == tenant)
            .map(|(_, u)| *u)
            .find(|u| st.address_of(*u).is_some_and(|e| same_email(&e, email))))
    }

    async fn holds_address(&self, user: UserId, email: &str) -> Result<bool> {
        let held = self.area.lock().address_of(user);
        Ok(held.is_some_and(|e| same_email(&e, email)))
    }

    async fn left_at(&self, tenant: TenantId, user: UserId) -> Result<Option<OffsetDateTime>> {
        Ok(self.area.lock().left_at.get(&(tenant, user)).copied())
    }

    async fn add_guest_from_email_grant(
        &self,
        tenant: TenantId,
        user: UserId,
        data: serde_json::Value,
    ) -> Result<()> {
        let now = crate::now();
        let added = {
            let mut st = self.area.lock();
            if st.memberships.contains_key(&(tenant, user)) || !st.users.contains_key(&user) {
                false
            } else {
                let order = st.next_order();
                st.memberships.insert(
                    (tenant, user),
                    MembershipRow {
                        role: MemberRole::Guest,
                        content_role: None,
                        joined_at: now,
                        role_since: now,
                        role_lowered_at: None,
                        order,
                    },
                );
                true
            }
        };
        if added {
            self.area
                .relate(relations::membership(
                    tenant,
                    user,
                    None,
                    Some((MemberRole::Guest, None)),
                ))
                .await?;
            let ctx = Context {
                tenant,
                actor: Actor::user(user),
                scope: None,
                idempotency_key: None,
            };
            self.area
                .audit(&ctx, "member.added", "member", user, data)
                .await?;
        }
        Ok(())
    }

    async fn record_email_grants_bound(
        &self,
        tenant: TenantId,
        user: UserId,
        data: serde_json::Value,
    ) -> Result<()> {
        let ctx = Context {
            tenant,
            actor: Actor::user(user),
            scope: None,
            idempotency_key: None,
        };
        self.area
            .audit(&ctx, "email_grants.bound", "user", user, data)
            .await
    }

    async fn principal_names(
        &self,
        tenant: TenantId,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, PrincipalName>> {
        let st = self.area.lock();
        let mut names = HashMap::new();
        for id in ids {
            let user = UserId(*id);
            let name = if let (Some(_), Some(u)) =
                (st.memberships.get(&(tenant, user)), st.users.get(&user))
            {
                Some(PrincipalName {
                    display_name: u.user.display_name.clone(),
                    email: Some(u.user.email.clone()),
                    owner: None,
                })
            } else if let Some(a) = st
                .agents
                .get(&AgentId(*id))
                .filter(|a| a.tenant_id == tenant)
            {
                Some(PrincipalName {
                    display_name: a.name.clone(),
                    email: None,
                    owner: Some(a.owner_id),
                })
            } else {
                st.principal_names
                    .get(&(tenant, *id))
                    .map(|n| PrincipalName {
                        display_name: n.clone(),
                        email: None,
                        owner: None,
                    })
            };
            if let Some(n) = name {
                names.insert(*id, n);
            }
        }
        Ok(names)
    }

    async fn list_members(&self, ctx: &Context, page: PageRequest) -> Result<Page<Member>> {
        let user = caller_user(ctx)?;
        let items = {
            let st = self.area.lock();
            require_role(st.role_of(ctx.tenant, user), MemberRole::Member)?;
            let mut rows: Vec<(u64, Member)> = st
                .memberships
                .iter()
                .filter(|((t, _), _)| *t == ctx.tenant)
                .filter_map(|((t, u), m)| {
                    st.users.get(u).map(|usr| {
                        (
                            m.order,
                            Member {
                                tenant_id: *t,
                                user_id: *u,
                                email: usr.user.email.clone(),
                                display_name: usr.user.display_name.clone(),
                                role: m.role,
                                content_role: m.content_role,
                                joined_at: m.joined_at,
                            },
                        )
                    })
                })
                .collect();
            rows.sort_by_key(|(o, _)| *o);
            rows.into_iter().map(|(_, m)| m).collect()
        };
        page_of(items, &page)
    }

    async fn update_member(
        &self,
        ctx: &Context,
        user: UserId,
        role: MemberRole,
        content_role: Option<crate::authz::Role>,
    ) -> Result<Member> {
        let caller = require_user_actor(ctx)?;
        // The limit lock of the tenant: a guest who becomes a member counts (card PLAN-2).
        let _limits = self.area.hold_limits(ctx.tenant).await;
        let (old, new, tuples, ended, waiting_invitations) = {
            let mut st = self.area.lock();
            let caller_role = require_role(st.role_of(ctx.tenant, caller), MemberRole::Admin)?;
            let (old, old_content) = st
                .memberships
                .get(&(ctx.tenant, user))
                .map(|m| (m.role, m.content_role))
                .ok_or_else(|| Error::not_found("member"))?;
            check_role_change(caller_role, old, role, st.owner_count(ctx.tenant))?;
            let content = content_role_after(old, old_content, role, content_role)?;
            if old == MemberRole::Guest && role != MemberRole::Guest {
                let t = st
                    .tenants
                    .get(&ctx.tenant)
                    .ok_or_else(|| Error::not_found("tenant"))?;
                let members = st.member_count(ctx.tenant);
                check_member_limit(tenant_limits(t.plan, members).members, members)?;
            }
            if old != MemberRole::Guest && role == MemberRole::Guest {
                // As the Postgres store: the person's agents move to the guest's limit (T-333).
                let plan = st
                    .tenants
                    .get(&ctx.tenant)
                    .map(|t| t.plan)
                    .ok_or_else(|| Error::not_found("tenant"))?;
                let live = st
                    .agents
                    .values()
                    .filter(|a| {
                        a.tenant_id == ctx.tenant && a.owner_id == user && a.disabled_at.is_none()
                    })
                    .count();
                check_guest_agents(plan, u32::try_from(live).unwrap_or(u32::MAX))?;
            }
            let (old, new) = ((old, old_content), (role, content));
            let lowered = rules::lowers_role(old, new);
            let now = crate::now();
            // Never before the newest open invitation in the tenant, as in Postgres (card
            // INV-ROLE).
            let newest_open = st
                .invitations
                .values()
                .filter(|r| {
                    r.inv.tenant_id == ctx.tenant
                        && r.inv.accepted_at.is_none()
                        && r.revoked_at.is_none()
                })
                .map(|r| r.inv.created_at)
                .max();
            if old != new
                && let Some(m) = st.memberships.get_mut(&(ctx.tenant, user))
            {
                m.role = role;
                m.content_role = content;
                // Every change of the role or the content role dates the membership anew
                // (decision 0002-6 with 0003-1).
                m.role_since = now;
                if lowered {
                    m.role_lowered_at = m.role_lowered_at.max(newest_open).max(Some(now));
                }
            }
            // A person who may no longer invite leaves no open invitation behind (card MAIL-1,
            // AUTH-3).
            let ended = if rules::ends_invitations(old.0, Some(new.0)) {
                revoke_invitations(&mut st, ctx.tenant, |inv| {
                    inv.invited_by.effective_user() == Some(user)
                })
            } else {
                0
            };
            // A downward change ends open invitations to the person's verified address that would
            // give more than the new role (card INV-ROLE).
            let waiting_invitations = if lowered {
                let address = st.address_of(user);
                let above = |inv: &Invitation| {
                    address.as_ref().is_some_and(|a| same_email(&inv.email, a))
                        && rules::raises_role(new, (inv.role, inv.content_role))
                };
                revoke_invitations(&mut st, ctx.tenant, above)
            } else {
                0
            };
            (
                old,
                new,
                relations::membership(ctx.tenant, user, Some(old), Some(new)),
                ended,
                waiting_invitations,
            )
        };
        if old != new {
            self.area.relate(tuples).await?;
            self.area
                .audit(
                    ctx,
                    "member.role_changed",
                    "member",
                    user,
                    serde_json::json!({
                        "old_role": old.0,
                        "new_role": new.0,
                        "old_content_role": old.1,
                        "new_content_role": new.1,
                        "invitations_revoked": ended,
                        "waiting_invitations_ended": waiting_invitations,
                    }),
                )
                .await?;
            self.area.record_invalidation(
                crate::gateway_invalidations::NewInvalidation::tenant_access_changed(ctx.tenant),
            );
        }
        self.member(ctx.tenant, user)
            .ok_or_else(|| Error::not_found("member"))
    }

    async fn remove_member(&self, ctx: &Context, user: UserId) -> Result<()> {
        let caller = require_user_actor(ctx)?;
        // The limit lock of the tenant, before any role is read (card TREE-1, AUTHZ-3).
        let _limits = self.area.hold_limits(ctx.tenant).await;
        let old = {
            let st = self.area.lock();
            let caller_role = st
                .role_of(ctx.tenant, caller)
                .ok_or_else(|| Error::not_found("tenant"))?;
            if caller != user {
                require_role(Some(caller_role), MemberRole::Admin)?;
            }
            let target_role = st
                .role_of(ctx.tenant, user)
                .ok_or_else(|| Error::not_found("member"))?;
            check_removal(
                caller,
                caller_role,
                user,
                target_role,
                st.owner_count(ctx.tenant),
            )?;
            target_role
        };
        // The sharing side first: direct grants and the user's share links.
        if let Some(c) = self.area.cleanup_hook() {
            c.member_removed(ctx, user).await?;
        }
        // Then the user's app role grants and their `holder` tuples (backlog S-43).
        if let Some(c) = self.area.role_cleanup_hook() {
            c.member_removed(ctx, user).await?;
        }
        let cleanup = self.raw_cleanup.read().expect("raw cleanup").clone();
        if let Some(cleanup) = cleanup {
            cleanup.member_removed(ctx, user).await?;
        }
        let events = self.event_cleanup.read().expect("event cleanup").clone();
        if let Some(events) = events {
            events.member_removed(ctx, user).await?;
        }
        // And what waits for the person's verified address, or a later sign-in lets them in
        // again as a guest (card PEOPLE).
        let address = self.area.lock().address_of(user);
        let (mut waiting_grants, mut waiting_roles) = (0, 0);
        if let Some(email) = &address {
            if let Some(c) = self.area.cleanup_hook() {
                waiting_grants = c.end_waiting_grants(ctx, email).await?;
            }
            if let Some(c) = self.area.role_cleanup_hook() {
                waiting_roles = c.end_waiting_grants(ctx, email).await?;
            }
        }
        let (ended_agents, invitations, waiting_invitations): (Vec<AgentId>, usize, usize) = {
            let mut st = self.area.lock();
            let now = crate::now();
            // The time of the removal is never before the newest open invitation, as in Postgres
            // (backlog T-594).
            let newest_open = st
                .invitations
                .values()
                .filter(|r| {
                    r.inv.tenant_id == ctx.tenant
                        && r.inv.accepted_at.is_none()
                        && r.revoked_at.is_none()
                })
                .map(|r| r.inv.created_at)
                .max();
            // With an open invitation of their own, the person could come back, also as an admin
            // (card MAIL-1, AUTH-3).
            let invitations = revoke_invitations(&mut st, ctx.tenant, |inv| {
                inv.invited_by.effective_user() == Some(user)
            });
            // And those that others sent to their address (card PEOPLE).
            let to_them =
                |inv: &Invitation| address.as_ref().is_some_and(|a| same_email(&inv.email, a));
            let waiting_invitations = revoke_invitations(&mut st, ctx.tenant, to_them);
            // Keep the name for the activity log of this tenant (decision 0003-5).
            if let Some(name) = st.users.get(&user).map(|u| u.user.display_name.clone()) {
                st.principal_names.insert((ctx.tenant, user.0), name);
            }
            st.memberships.remove(&(ctx.tenant, user));
            let left = newest_open.map_or(now, |open| now.max(open));
            st.left_at.insert((ctx.tenant, user), left);
            let mut ended = Vec::new();
            for a in st.agents.values_mut() {
                if a.tenant_id == ctx.tenant && a.owner_id == user {
                    a.disabled_at = Some(now);
                    a.disabled_reason = Some(DisabledReason::OwnerLeft);
                    ended.push(a.id);
                }
            }
            for g in st.oauth_grants.values_mut() {
                if g.tenant_id == ctx.tenant && ended.contains(&g.agent_id) && g.ended_at.is_none()
                {
                    g.end(now);
                }
            }
            for p in st.app_passwords.values_mut() {
                if p.user_id == user && p.pw.tenant_id == ctx.tenant && p.pw.revoked_at.is_none() {
                    p.pw.revoked_at = Some(now);
                }
            }
            (ended, invitations, waiting_invitations)
        };
        self.area
            .relate(relations::removed(ctx.tenant, user))
            .await?;
        self.area
            .audit(
                ctx,
                "member.removed",
                "member",
                user,
                serde_json::json!({
                    "role": old,
                    "waiting_grants_ended": waiting_grants,
                    "waiting_app_role_grants_ended": waiting_roles,
                    "waiting_invitations_ended": waiting_invitations,
                    "agents_disabled": ended_agents,
                    "invitations_revoked": invitations,
                }),
            )
            .await?;
        self.area.record_invalidation(
            crate::gateway_invalidations::NewInvalidation::tenant_access_changed(ctx.tenant),
        );
        Ok(())
    }

    async fn invite_as(
        &self,
        ctx: &Context,
        email: String,
        role: MemberRole,
        content_role: Option<crate::authz::Role>,
        message: Option<String>,
    ) -> Result<(Invitation, String)> {
        let caller = require_user_actor(ctx)?;
        let email = check_email(&email)?;
        if role == MemberRole::Owner {
            return Err(crate::identity::invalid(
                "an invitation has the role guest, member or admin",
            ));
        }
        let content_role = invitation_content_role(role, content_role)?;
        if message.as_ref().is_some_and(|m| m.chars().count() > 1000) {
            return Err(crate::identity::invalid(
                "the message must have at most 1000 characters",
            ));
        }
        let (inv, token, tenant_name, tenant_kind, inviter) = {
            let mut st = self.area.lock();
            // Later than each role change and each removal that is already stored, and the end
            // counts from now, as in Postgres (card INV-ROLE, backlog T-594).
            let lowered = st
                .memberships
                .iter()
                .filter(|((t, _), _)| *t == ctx.tenant)
                .filter_map(|(_, m)| m.role_lowered_at)
                .max();
            let removed = st
                .left_at
                .iter()
                .filter(|((t, _), _)| *t == ctx.tenant)
                .map(|(_, at)| *at)
                .max();
            let floor = lowered.max(removed);
            let now = crate::now();
            let made = floor.map_or(now, |f| now.max(f + time::Duration::microseconds(1)));
            require_role(st.role_of(ctx.tenant, caller), MemberRole::Admin)?;
            let t = st
                .tenants
                .get(&ctx.tenant)
                .cloned()
                .ok_or_else(|| Error::not_found("tenant"))?;
            if role == MemberRole::Guest && !t.policy.allow_guests {
                return Err(Error::Api(
                    crate::error::ApiError::new(
                        ErrorCode::PermissionDenied,
                        "the tenant policy does not allow guests",
                    )
                    .with_hint("an admin can turn on allow_guests in the tenant policy"),
                ));
            }
            if role != MemberRole::Guest {
                let members = st.member_count(ctx.tenant);
                check_member_limit(tenant_limits(t.plan, members).members, members)?;
            }
            let open = st.invitations.values().any(|r| {
                r.inv.tenant_id == ctx.tenant
                    && r.inv.accepted_at.is_none()
                    && r.revoked_at.is_none()
                    && r.inv.email.eq_ignore_ascii_case(&email)
            });
            if open {
                return Err(Error::Api(
                    crate::error::ApiError::new(
                        ErrorCode::Conflict,
                        "an open invitation for this email exists",
                    )
                    .with_hint("revoke it first to send a new one"),
                ));
            }
            let token = secret::random_secret(INVITATION_PREFIX);
            let inv = Invitation {
                id: InvitationId::new(),
                tenant_id: ctx.tenant,
                email: email.clone(),
                role,
                content_role,
                invited_by: ctx.actor,
                created_at: made,
                expires_at: now + time::Duration::days(INVITATION_DAYS),
                accepted_at: None,
            };
            st.invitations.insert(
                inv.id,
                InvitationRow {
                    inv: inv.clone(),
                    token_hash: secret::sha256(&token),
                    revoked_at: None,
                    accepted_by: None,
                },
            );
            let inviter = st
                .users
                .get(&caller)
                .map(|u| u.user.display_name.clone())
                .unwrap_or_default();
            (inv, token, t.name, t.kind, inviter)
        };
        self.area
            .audit(
                ctx,
                "invitation.created",
                "invitation",
                inv.id,
                serde_json::json!({
                    "email": inv.email,
                    "role": inv.role,
                    "content_role": inv.content_role,
                }),
            )
            .await?;
        let url = accept_url(&self.area.deps.public_url, &token);
        // The in-memory store sends at once (no outbox in memory).
        let mail = crate::mailing::InvitationFields {
            space: tenant_name,
            inviter,
            role: inv.role,
            expires_at: inv.expires_at,
            message: message.clone(),
            personal: tenant_kind == TenantKind::Personal,
        }
        .render(&inv.email, &url);
        if let Err(e) = self.area.deps.mailer.send(mail).await {
            tracing::warn!(error = %e, "the invitation email was not sent");
        }
        Ok((inv, token))
    }

    async fn list_invitations(&self, ctx: &Context, page: PageRequest) -> Result<Page<Invitation>> {
        let caller = require_user_actor(ctx)?;
        let now = crate::now();
        let items = {
            let st = self.area.lock();
            require_role(st.role_of(ctx.tenant, caller), MemberRole::Admin)?;
            let mut v: Vec<Invitation> = st
                .invitations
                .values()
                .filter(|r| {
                    r.inv.tenant_id == ctx.tenant
                        && r.inv.accepted_at.is_none()
                        && r.revoked_at.is_none()
                        && r.inv.expires_at > now
                })
                .map(|r| r.inv.clone())
                .collect();
            v.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
            v
        };
        page_of(items, &page)
    }

    async fn revoke_invitation(&self, ctx: &Context, id: InvitationId) -> Result<()> {
        let caller = require_user_actor(ctx)?;
        {
            let mut st = self.area.lock();
            require_role(st.role_of(ctx.tenant, caller), MemberRole::Admin)?;
            match st.invitations.get_mut(&id) {
                Some(r)
                    if r.inv.tenant_id == ctx.tenant
                        && r.inv.accepted_at.is_none()
                        && r.revoked_at.is_none() =>
                {
                    r.revoked_at = Some(crate::now());
                }
                _ => return Err(Error::not_found("invitation")),
            }
        }
        self.area
            .audit(
                ctx,
                "invitation.revoked",
                "invitation",
                id,
                serde_json::json!({}),
            )
            .await
    }

    async fn accept_invitation(&self, actor: &Actor, token: &str) -> Result<Member> {
        if !actor.is_user() || actor.actor.kind != PrincipalKind::User {
            return Err(Error::user_required());
        }
        let user = UserId(actor.actor.id.0);
        let hash = secret::sha256(token.trim());
        let now = crate::now();
        // The limit lock of the invitation's tenant (card PLAN-2): a new member counts. An
        // unknown token takes none; the lookup below answers it.
        let invited_to = self
            .area
            .lock()
            .invitations
            .values()
            .find(|r| secret::constant_time_eq(&r.token_hash, &hash))
            .map(|r| r.inv.tenant_id);
        let _limits = match invited_to {
            Some(t) => Some(self.area.hold_limits(t).await),
            None => None,
        };
        let (tenant, old, new, new_content, email, already) = {
            let mut st = self.area.lock();
            let (id, inv, accepted_by) = st
                .invitations
                .values()
                .find(|r| secret::constant_time_eq(&r.token_hash, &hash))
                .filter(|r| r.revoked_at.is_none() && r.inv.expires_at > now)
                .map(|r| (r.inv.id, r.inv.clone(), r.accepted_by))
                .ok_or_else(|| Error::not_found("invitation"))?;
            if inv.accepted_at.is_some() {
                if accepted_by == Some(user) {
                    let (role, content) = st
                        .memberships
                        .get(&(inv.tenant_id, user))
                        .map(|m| (m.role, m.content_role))
                        .ok_or_else(|| Error::not_found("invitation"))?;
                    (
                        inv.tenant_id,
                        Some((role, content)),
                        role,
                        content,
                        inv.email,
                        true,
                    )
                } else {
                    return Err(Error::Api(
                        crate::error::ApiError::new(
                            ErrorCode::Conflict,
                            "the invitation was already accepted",
                        )
                        .with_hint("ask the tenant admin for a new invitation"),
                    ));
                }
            } else {
                if !st.users.contains_key(&user) {
                    return Err(Error::not_found("user"));
                }
                // The inviter must still be allowed to invite (card MAIL-1, AUTH-3).
                let inviter = inv
                    .invited_by
                    .effective_user()
                    .and_then(|u| st.role_of(inv.tenant_id, u));
                if !rules::may_invite(inviter) {
                    return Err(Error::not_found("invitation"));
                }
                // An invitation of before the person left does not let them in again, whatever
                // its address (card PEOPLE).
                let left = st.left_at.get(&(inv.tenant_id, user));
                if left.is_some_and(|left| inv.created_at <= *left) {
                    return Err(Error::not_found("invitation"));
                }
                let membership = st.memberships.get(&(inv.tenant_id, user));
                let current = membership.map(|m| (m.role, m.content_role));
                let lowered = membership.and_then(|m| m.role_lowered_at);
                // An invitation made at or before the member's last downward role change never
                // raises their role or content role (card INV-ROLE).
                if let (Some(current), Some(lowered)) = (current, lowered)
                    && inv.created_at <= lowered
                    && rules::raises_role(current, (inv.role, inv.content_role))
                {
                    return Err(Error::not_found("invitation"));
                }
                let old = current.map(|c| c.0);
                let new = accepted_role(old, inv.role);
                let new_content = accepted_content_role(current, new, inv.content_role);
                let t = st
                    .tenants
                    .get(&inv.tenant_id)
                    .ok_or_else(|| Error::not_found("invitation"))?;
                // The policy may have changed since the invitation was sent.
                if new == MemberRole::Guest && !t.policy.allow_guests {
                    return Err(Error::Api(
                        crate::error::ApiError::new(
                            ErrorCode::PermissionDenied,
                            "the tenant policy does not allow guests",
                        )
                        .with_hint(
                            "ask the tenant admin to turn on allow_guests, or to invite you as a member",
                        ),
                    ));
                }
                if new != MemberRole::Guest && old.is_none_or(|o| o == MemberRole::Guest) {
                    let members = st.member_count(inv.tenant_id);
                    check_member_limit(tenant_limits(t.plan, members).members, members)?;
                }
                let order = st.next_order();
                st.memberships
                    .entry((inv.tenant_id, user))
                    .and_modify(|m| {
                        m.role = new;
                        m.role_since = now;
                        m.content_role = new_content;
                    })
                    .or_insert(MembershipRow {
                        role: new,
                        content_role: new_content,
                        joined_at: now,
                        role_since: now,
                        role_lowered_at: None,
                        order,
                    });
                if let Some(r) = st.invitations.get_mut(&id) {
                    r.inv.accepted_at = Some(now);
                    r.accepted_by = Some(user);
                }
                (inv.tenant_id, current, new, new_content, inv.email, false)
            }
        };
        if !already {
            self.area
                .relate(relations::membership(
                    tenant,
                    user,
                    old,
                    Some((new, new_content)),
                ))
                .await?;
            let ctx = Context {
                tenant,
                actor: *actor,
                scope: None,
                idempotency_key: None,
            };
            if let Some(c) = self.area.cleanup_hook() {
                c.invitation_accepted(&ctx, &email, user).await?;
            }
            if let Some(roles) = self.area.role_cleanup_hook() {
                roles.invitation_accepted(&ctx, &email, user).await?;
            }
            self.area
                .audit(
                    &ctx,
                    "invitation.accepted",
                    "member",
                    user,
                    serde_json::json!({ "role": new, "content_role": new_content }),
                )
                .await?;
            self.area.record_invalidation(
                crate::gateway_invalidations::NewInvalidation::tenant_access_changed(tenant),
            );
        }
        self.member(tenant, user)
            .ok_or_else(|| Error::not_found("member"))
    }

    async fn preview_invitation(&self, token: &str) -> Result<InvitationPreview> {
        let hash = secret::sha256(token.trim());
        let now = crate::now();
        let (inv, state, tenant) = {
            let st = self.area.lock();
            let r = st
                .invitations
                .values()
                .find(|r| secret::constant_time_eq(&r.token_hash, &hash))
                .ok_or_else(|| Error::not_found("invitation"))?;
            let ended =
                rules::invitation_ended_at(r.revoked_at, r.inv.accepted_at, r.inv.expires_at, now);
            if !rules::preview_still_answers(ended, now) {
                return Err(Error::not_found("invitation"));
            }
            let state =
                rules::invitation_state(r.revoked_at, r.inv.accepted_at, r.inv.expires_at, now);
            let tenant = st
                .tenants
                .get(&r.inv.tenant_id)
                .cloned()
                .ok_or_else(|| Error::not_found("invitation"))?;
            (r.inv.clone(), state, tenant)
        };
        if !rules::preview_shows_details(state) {
            return Ok(InvitationPreview {
                state,
                details: None,
            });
        }
        let inviter = inv.invited_by.actor.id.0;
        let inviter_display_name = self
            .principal_names(inv.tenant_id, &[inviter])
            .await?
            .remove(&inviter)
            .map(|n| n.display_name);
        Ok(InvitationPreview {
            state,
            details: Some(InvitationDetails {
                tenant_name: tenant.name,
                tenant_kind: tenant.kind,
                inviter_display_name,
                role: inv.role,
                content_role: inv.content_role,
                expires_at: inv.expires_at,
                email_masked: rules::mask_email(&inv.email),
            }),
        })
    }

    async fn usage(&self, ctx: &Context) -> Result<Usage> {
        let user = caller_user(ctx)?;
        let st = self.area.lock();
        require_role(st.role_of(ctx.tenant, user), MemberRole::Member)?;
        Ok(Usage {
            storage_bytes: 0,
            nodes: 0,
            // The agents counted against the tenant's limit (not those of guests,
            // `agents::guest_agent_limit`).
            agents: st
                .agents
                .values()
                .filter(|a| a.tenant_id == ctx.tenant && a.disabled_at.is_none())
                .filter(|a| st.role_of(ctx.tenant, a.owner_id) != Some(MemberRole::Guest))
                .count() as u32,
            members: st.member_count(ctx.tenant),
            databases: None,
            apps: None,
        })
    }

    async fn usage_of(&self, tenant: TenantId) -> Result<Usage> {
        let st = self.area.lock();
        if !st.tenants.contains_key(&tenant) {
            return Err(Error::not_found("tenant"));
        }
        Ok(Usage {
            storage_bytes: 0,
            nodes: 0,
            agents: st
                .agents
                .values()
                .filter(|a| a.tenant_id == tenant && a.disabled_at.is_none())
                .filter(|a| st.role_of(tenant, a.owner_id) != Some(MemberRole::Guest))
                .count() as u32,
            members: st.member_count(tenant),
            databases: None,
            apps: None,
        })
    }

    async fn most_guest_agents(&self, tenant: TenantId) -> Result<u32> {
        let st = self.area.lock();
        if !st.tenants.contains_key(&tenant) {
            return Err(Error::not_found("tenant"));
        }
        let mut per_guest: HashMap<UserId, u32> = HashMap::new();
        for a in st.agents.values().filter(|a| {
            a.tenant_id == tenant
                && a.disabled_at.is_none()
                && st.role_of(tenant, a.owner_id) == Some(MemberRole::Guest)
        }) {
            *per_guest.entry(a.owner_id).or_default() += 1;
        }
        Ok(per_guest.into_values().max().unwrap_or(0))
    }

    async fn hold_limits(&self, tenant: TenantId) -> Result<LimitHold> {
        let guard = self.area.hold_limits(tenant).await;
        let plan = self
            .area
            .lock()
            .tenants
            .get(&tenant)
            .map(|t| t.plan)
            .ok_or_else(|| Error::not_found("tenant"))?;
        Ok(LimitHold::new(tenant, plan, Box::new(guard)))
    }

    async fn version_grace(&self, tenant: TenantId) -> Result<Option<VersionGrace>> {
        let st = self.area.lock();
        if !st.tenants.contains_key(&tenant) {
            return Err(Error::not_found("tenant"));
        }
        Ok(st.version_graces.get(&tenant).copied())
    }

    async fn set_plan_audited(
        &self,
        ctx: &Context,
        hold: LimitHold,
        plan: Plan,
        grace: Option<VersionGrace>,
        entry: crate::audit::NewAuditEntry,
    ) -> Result<Tenant> {
        if hold.tenant != ctx.tenant {
            return Err(Error::Internal(
                "a plan change under the limit lock of another tenant".into(),
            ));
        }
        let expected = hold.plan;
        // The limit lock stays held until the change and its entry are written.
        let _limits = hold
            .into_inner::<tokio::sync::OwnedMutexGuard<()>>()
            .ok_or_else(|| Error::Internal("a limit lock of another store".into()))?;
        let entry = with_plans(entry, expected, plan).normalized()?;
        // One plan change at a time, so a rollback never undoes a later change.
        let _serial = self.plan_changes.lock().await;
        let (t, old_grace) = {
            let mut st = self.area.lock();
            let t = st
                .tenants
                .get_mut(&ctx.tenant)
                .ok_or_else(|| Error::not_found("tenant"))?;
            if t.plan != expected {
                return Err(plan_changed());
            }
            t.plan = plan;
            let t = t.clone();
            let old_grace = st.version_graces.get(&ctx.tenant).copied();
            if let Some(g) = grace {
                st.version_graces.insert(ctx.tenant, g);
            }
            (t, old_grace)
        };
        // The memory store has no transaction: until the audit entry is written, a guard puts
        // the plan (and the grace) back when the entry fails or the future is dropped.
        let mut undo = PlanUndo {
            area: &self.area,
            tenant: ctx.tenant,
            from: plan,
            to: expected,
            grace: grace.map(|_| old_grace),
            armed: true,
        };
        if let Some(a) = &self.area.deps.audit {
            a.record(ctx, entry).await?;
        }
        undo.armed = false;
        Ok(t)
    }
}

/// Ends the open invitations of `tenant` that `which` picks. Returns how many.
fn revoke_invitations(
    st: &mut crate::identity::memory::State,
    tenant: TenantId,
    which: impl Fn(&Invitation) -> bool,
) -> usize {
    let now = crate::now();
    let mut ended = 0;
    for r in st.invitations.values_mut() {
        if r.inv.tenant_id == tenant
            && which(&r.inv)
            && r.inv.accepted_at.is_none()
            && r.revoked_at.is_none()
        {
            r.revoked_at = Some(now);
            ended += 1;
        }
    }
    ended
}

/// The link of the invitation email: the accept page of the web UI.
pub fn accept_url(public_url: &str, token: &str) -> String {
    format!(
        "{}/invitations/accept#token={}",
        public_url.trim_end_matches('/'),
        token
    )
}

/// Puts a tenant's plan back from `from` to `to` when dropped while armed, and only when the plan
/// is still `from` (`MemoryTenantStore::set_plan_audited`).
struct PlanUndo<'a> {
    area: &'a MemoryArea,
    tenant: TenantId,
    from: Plan,
    to: Plan,
    /// The grace to put back, when the change set one (`Some(None)`: none before).
    grace: Option<Option<VersionGrace>>,
    armed: bool,
}

impl Drop for PlanUndo<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut st = self.area.lock();
        if let Some(t) = st.tenants.get_mut(&self.tenant)
            && t.plan == self.from
        {
            t.plan = self.to;
            match self.grace {
                Some(Some(g)) => {
                    st.version_graces.insert(self.tenant, g);
                }
                Some(None) => {
                    st.version_graces.remove(&self.tenant);
                }
                None => {}
            }
        }
    }
}
