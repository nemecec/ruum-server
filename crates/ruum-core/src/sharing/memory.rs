//! In-memory sharing store, for unit tests and for running without Docker.
//!
//! It follows the same rules as the Postgres store ([`super::rules`]) and passes the same
//! conformance suite. Relationships go straight to the engine (no outbox in memory); journal
//! entries go to the shared [`MemoryJournal`].
//!
//! Known limits of the in-memory store: a grant to a user from another tenant does not add a
//! guest membership (the `TenantStore` trait has no method for it), and the node revision does not
//! change on `update_node_sharing` (the node store owns it).

use super::rules;
use super::*;
use crate::authz::{self, Authz, Permission, RelationshipUpdate, tuples};
use crate::error::{Error, ErrorCode};
use crate::journal::memory::MemoryJournal;
use crate::journal::{ChangeInfo, EventType, NewEntry};
use crate::mailing::rate::MemoryCounters;
use crate::nodes::NodeStore;
use crate::tenants::mail::Mailer;
use crate::tenants::{MemberRole, TenantStore};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
struct GrantRow {
    tenant: TenantId,
    grant: Grant,
}

#[derive(Clone, Debug)]
struct LinkRow {
    tenant: TenantId,
    link: ShareLink,
    token_hash: Vec<u8>,
    password_hash: Option<String>,
}

#[derive(Clone, Debug)]
struct IndexRow {
    tenant: TenantId,
    user: UserId,
    node: NodeId,
    grant: GrantId,
    role: Role,
    shared_by: Actor,
    shared_at: OffsetDateTime,
}

#[derive(Debug, Default)]
struct State {
    grants: Vec<GrantRow>,
    links: Vec<LinkRow>,
    index: Vec<IndexRow>,
    editors_can_share: HashMap<(TenantId, NodeId), Option<bool>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RightsSnapshot {
    access: Option<(MemberRole, Option<Role>)>,
    members_can_share: bool,
    chain: Vec<(NodeId, Option<bool>)>,
    grants: Vec<(GrantId, Role)>,
}

/// The in-memory store. It takes the other in-memory modules it works with.
pub struct MemorySharingStore {
    authz: Arc<dyn Authz>,
    nodes: Arc<dyn NodeStore>,
    tenants: Arc<dyn TenantStore>,
    journal: Arc<MemoryJournal>,
    freshness: Arc<dyn authz::Freshness>,
    state: Mutex<State>,
    /// Held across a whole grant change (a new grant, `update_grant`, `remove_grant`, a bind, a
    /// removal of a person), so two concurrent changes of one grant never both act on the same
    /// old state. Taken after the limit lock and `NodeStore::hold_writes`.
    grant_writes: tokio::sync::Mutex<()>,
    /// The mailer and the public URL of share emails ([`MemorySharingStore::set_mail`]).
    /// Without them no share email is sent (`notified: false`).
    mail: std::sync::OnceLock<(Arc<dyn Mailer>, String)>,
    /// The `addGrant` and share mail limits.
    counters: MemoryCounters,
    /// The share mails sent: tenant, recipient (lower case), node and time.
    recent_mails: Mutex<Vec<(TenantId, String, NodeId, OffsetDateTime)>>,
    /// The key that seals paging cursors.
    cursor_key: std::sync::RwLock<[u8; 32]>,
}

impl std::fmt::Debug for MemorySharingStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemorySharingStore").finish_non_exhaustive()
    }
}

impl MemorySharingStore {
    fn cursor_key(&self) -> [u8; 32] {
        *self.cursor_key.read().unwrap_or_else(|e| e.into_inner())
    }

    /// The store over the shared in-memory modules (`Services::in_memory` builds them once).
    /// There is no `Default`: a store with its own private modules would write grants to an
    /// engine that no other area checks.
    pub fn new(
        authz: Arc<dyn Authz>,
        nodes: Arc<dyn NodeStore>,
        tenants: Arc<dyn TenantStore>,
        journal: Arc<MemoryJournal>,
    ) -> Self {
        Self {
            authz,
            nodes,
            tenants,
            journal,
            freshness: Arc::new(authz::NoFreshness),
            state: Mutex::new(State::default()),
            cursor_key: std::sync::RwLock::new(rand::random()),
            grant_writes: tokio::sync::Mutex::new(()),
            mail: std::sync::OnceLock::new(),
            counters: MemoryCounters::default(),
            recent_mails: Mutex::new(Vec::new()),
        }
    }

    /// Replaces the freshness source used to load per-tenant consistency floors.
    pub fn with_freshness(mut self, freshness: Arc<dyn authz::Freshness>) -> Self {
        self.freshness = freshness;
        self
    }

    /// Sends share emails with `mailer`, with links to `public_url`. The in-memory store sends
    /// at once (there is no outbox in memory). Set once; later calls are ignored.
    pub fn set_mail(&self, mailer: Arc<dyn Mailer>, public_url: String) {
        let _ = self.mail.set((mailer, public_url));
    }

    /// The address in `name` when `user` holds it now.
    async fn held_address(
        &self,
        user: UserId,
        name: Option<&crate::tenants::PrincipalName>,
    ) -> Result<Option<String>> {
        let Some(email) = name.and_then(|n| n.email.clone()) else {
            return Ok(None);
        };
        let held = self.tenants.holds_address(user, &email).await?;
        Ok(held.then_some(email))
    }

    /// Sends the share email of a new grant (see the Postgres store's `queue_share_mail` for
    /// the rules). Returns whether a mail was sent.
    async fn share_mail(
        &self,
        ctx: &Context,
        node: &Node,
        grantee: &Grantee,
        role: Role,
        message: Option<&str>,
    ) -> Result<bool> {
        use crate::mailing::{self as m, ShareFields};
        let Some((mailer, public_url)) = self.mail.get() else {
            return Ok(false);
        };
        let Some(sender) = ctx.actor.effective_user() else {
            return Ok(false);
        };
        let names = self
            .tenants
            .principal_names(ctx.tenant, &[sender.0, grantee_user(grantee)])
            .await?;
        let me = names.get(&sender.0);
        let (to, email_grant) = match grantee {
            Grantee::Email { email } => (email.clone(), true),
            Grantee::User { id } => match self.held_address(*id, names.get(&id.0)).await? {
                Some(to) => (to, false),
                None => return Ok(false),
            },
            Grantee::TenantMembers => return Ok(false),
        };
        let reply_to = self.held_address(sender, me).await?;
        if reply_to
            .as_deref()
            .is_some_and(|e| e.eq_ignore_ascii_case(&to))
        {
            return Ok(false);
        }
        let now = crate::now();
        let key = to.to_lowercase();
        {
            let mut recent = self.recent_mails.lock().unwrap_or_else(|e| e.into_inner());
            let since = now - time::Duration::seconds(m::SHARE_MAIL_REPEAT_SECONDS);
            recent.retain(|r| r.3 > since);
            if recent
                .iter()
                .any(|r| r.0 == ctx.tenant && r.1 == key && r.2 == node.id)
            {
                return Ok(false);
            }
            let user_key = m::share_mail_user_key(sender.0);
            let w = m::SHARE_MAIL_WINDOW_SECONDS;
            if self.counters.peek(ctx.tenant, &user_key, w) >= m::SHARE_MAIL_PER_USER
                || self.counters.peek(ctx.tenant, m::SHARE_MAIL_TENANT_KEY, w)
                    >= m::SHARE_MAIL_PER_TENANT
            {
                return Ok(false);
            }
            self.counters.hit(ctx.tenant, &user_key, w);
            self.counters.hit(ctx.tenant, m::SHARE_MAIL_TENANT_KEY, w);
            recent.push((ctx.tenant, key.clone(), node.id, now));
        }
        let fields = ShareFields {
            sharer: me.map(|n| n.display_name.clone()).unwrap_or_default(),
            item: node.name.clone(),
            folder: node.kind == crate::nodes::NodeKind::Folder,
            role,
            message: message.map(str::to_string),
            email_grant,
            reply_to,
        };
        let mail = fields.render(&to, public_url, ctx.tenant.0, node.id.0);
        if let Err(e) = mailer.send(mail).await {
            tracing::warn!(error = %e, "the share email was not sent");
            // Only a sent mail holds back the next one.
            let mut recent = self.recent_mails.lock().unwrap_or_else(|e| e.into_inner());
            recent.retain(|r| *r != (ctx.tenant, key.clone(), node.id, now));
        }
        Ok(true)
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("sharing lock")
    }

    fn append(
        &self,
        ctx: &Context,
        node: &Node,
        event: EventType,
        data: serde_json::Value,
    ) -> Result<ChangeInfo> {
        let e = self.journal.append(
            ctx,
            NewEntry {
                node_id: Some(node.id),
                revision: Some(node.revision),
                event,
                data,
            },
        )?;
        Ok(ChangeInfo {
            seq: Some(e.seq),
            actor: ctx.actor,
            at: e.at,
        })
    }

    fn grant_subject(tenant: TenantId, grantee: &Grantee) -> Option<authz::SubjectRef> {
        match grantee {
            Grantee::User { id } => Some(tuples::grant_subject_user(*id)),
            Grantee::TenantMembers => Some(tuples::grant_subject_members(tenant)),
            Grantee::Email { .. } => None,
        }
    }

    fn find_grant(&self, tenant: TenantId, node: NodeId, id: GrantId) -> Result<Grant> {
        self.state()
            .grants
            .iter()
            .find(|g| g.tenant == tenant && g.grant.node_id == node && g.grant.id == id)
            .map(|g| g.grant.clone())
            .ok_or_else(|| Error::not_found("grant"))
    }

    /// `404` when the caller is no more in the tenant (as `caller_role` of the Postgres store).
    /// Called under the limit lock.
    async fn check_caller(&self, ctx: &Context) -> Result<()> {
        if let Some(u) = ctx.actor.effective_user()
            && self.tenants.role_of(ctx.tenant, u).await?.is_none()
        {
            return Err(Error::not_found("tenant"));
        }
        Ok(())
    }

    /// Reads the facts that affect `ctx`'s right on `node`, matching the Postgres store's
    /// snapshot so any concurrent change to membership, content role, sharing settings, ancestor
    /// chain or grants is caught under the lock.
    async fn rights_snapshot(&self, ctx: &Context, node: NodeId) -> Result<RightsSnapshot> {
        let access = match ctx.actor.effective_user() {
            Some(u) => self.tenants.access_of(ctx.tenant, u).await?,
            None => None,
        };
        let members_can_share = match self.tenants.find(ctx.tenant).await {
            Ok(t) => t.policy.members_can_share,
            Err(_) => true,
        };
        let chain_ids = match self.nodes.ancestors(ctx, node).await {
            Ok(mut a) => {
                a.push(node);
                a
            }
            Err(_) => Vec::new(),
        };
        let caller = ctx.actor.effective_user();
        let (chain, grants) = {
            let st = self.state();
            let chain = chain_ids
                .iter()
                .map(|id| {
                    (
                        *id,
                        st.editors_can_share
                            .get(&(ctx.tenant, *id))
                            .copied()
                            .flatten(),
                    )
                })
                .collect();
            let mut grants: Vec<(GrantId, Role)> = st
                .grants
                .iter()
                .filter(|g| g.tenant == ctx.tenant && chain_ids.contains(&g.grant.node_id))
                .filter(|g| match &g.grant.grantee {
                    Grantee::User { id } => caller == Some(*id),
                    Grantee::TenantMembers => true,
                    Grantee::Email { .. } => false,
                })
                .map(|g| (g.grant.id, g.grant.role))
                .collect();
            grants.sort_by_key(|(id, _)| *id);
            (chain, grants)
        };
        Ok(RightsSnapshot {
            access,
            members_can_share,
            chain,
            grants,
        })
    }

    async fn recheck_rights(
        &self,
        ctx: &Context,
        node: NodeId,
        before: &RightsSnapshot,
    ) -> Result<()> {
        self.check_caller(ctx).await?;
        let after = self.rights_snapshot(ctx, node).await?;
        if after != *before {
            return Err(rules::rights_changed());
        }
        Ok(())
    }

    /// Binds the email grants of `email` in `tenant` to `user` (invitation accepted, or a verified
    /// email of a trusted provider). Returns the bound grants. Those on a
    /// node in the trash wait for its restore (as in the Postgres store).
    pub async fn bind_email_grants(
        &self,
        tenant: TenantId,
        email: &str,
        user: UserId,
    ) -> Result<Vec<Grant>> {
        let ctx = Context {
            tenant,
            actor: crate::actor::Actor::user(user),
            scope: None,
            idempotency_key: None,
        };
        // The nodes stay as they are, and so do the grants, until the tuples are written.
        let _nodes = self.nodes.hold_writes().await;
        let _write = self.grant_writes.lock().await;
        let waiting: Vec<NodeId> = {
            let st = self.state();
            let theirs = st.grants.iter().filter(|g| {
                g.tenant == tenant
                    && matches!(&g.grant.grantee, Grantee::Email { email: e }
                        if crate::identity::same_email(e, email))
            });
            theirs.map(|g| g.grant.node_id).collect()
        };
        // A purged node, or an answer that fails, is not live.
        let left = self.tenants.left_at(tenant, user).await?;
        let mut live = Vec::new();
        for node in waiting {
            if matches!(self.nodes.is_trashed(&ctx, node).await, Ok(false)) {
                live.push(node);
            }
        }
        let mut updates = Vec::new();
        let done;
        {
            let mut st = self.state();
            let taken: Vec<NodeId> = st
                .grants
                .iter()
                .filter(|g| g.tenant == tenant && g.grant.grantee == (Grantee::User { id: user }))
                .map(|g| g.grant.node_id)
                .collect();
            let mut bound = Vec::new();
            for g in st.grants.iter_mut().filter(|g| g.tenant == tenant) {
                if let Grantee::Email { email: e } = &g.grant.grantee
                    && crate::identity::same_email(e, email)
                    && !taken.contains(&g.grant.node_id)
                    && live.contains(&g.grant.node_id)
                    && left.is_none_or(|l| g.grant.created_at > l)
                {
                    g.grant.grantee = Grantee::User { id: user };
                    updates.push(RelationshipUpdate::Touch(tuples::grant(
                        g.grant.node_id,
                        g.grant.role,
                        tuples::grant_subject_user(user),
                    )));
                    bound.push(g.grant.clone());
                }
            }
            done = bound.clone();
            for g in bound {
                st.index.push(IndexRow {
                    tenant,
                    user,
                    node: g.node_id,
                    grant: g.id,
                    role: g.role,
                    shared_by: g.created_by,
                    shared_at: g.created_at,
                });
            }
        }
        if !updates.is_empty() {
            self.authz.write(updates).await?;
        }
        Ok(done)
    }
}

#[async_trait]
impl SharingStore for MemorySharingStore {
    fn set_cursor_key(&self, key: [u8; 32]) {
        *self.cursor_key.write().unwrap_or_else(|e| e.into_inner()) = key;
    }

    async fn list_grants(
        &self,
        ctx: &Context,
        node: NodeId,
        page: PageRequest,
    ) -> Result<Page<Grant>> {
        rules::refuse_share_links(ctx)?;
        authz::require(&*self.authz, &*self.nodes, ctx, node, Permission::View).await?;
        self.nodes.get(ctx, node).await?;
        let mut on: Vec<NodeId> = self.nodes.ancestors(ctx, node).await?;
        on.push(node);
        let after = page
            .cursor
            .as_ref()
            .map(rules::parse_id_cursor)
            .transpose()?;
        let mut items: Vec<Grant> = self
            .state()
            .grants
            .iter()
            .filter(|g| g.tenant == ctx.tenant && on.contains(&g.grant.node_id))
            .filter(|g| after.is_none_or(|a| g.grant.id.0 > a))
            .map(|g| {
                let mut grant = g.grant.clone();
                grant.inherited_from = (grant.node_id != node).then_some(grant.node_id);
                grant
            })
            .collect();
        items.sort_by_key(|g| g.id);
        Ok(page_of(items, page.limit(), |g| g.id.0))
    }

    async fn share(&self, ctx: &Context, node: NodeId, req: NewGrant) -> Result<GrantAdded> {
        use crate::mailing as m;
        let NewGrant {
            grantee,
            role,
            notify,
            message,
        } = req;
        // The limits count every call, also refused ones (decision 0003-2).
        let user = ctx
            .actor
            .effective_user()
            .map(|u| u.0)
            .unwrap_or(ctx.actor.actor.id.0);
        let mine = self.counters.hit(
            ctx.tenant,
            &m::add_grant_user_key(user),
            m::ADD_GRANT_WINDOW_SECONDS,
        );
        let all = self.counters.hit(
            ctx.tenant,
            m::ADD_GRANT_TENANT_KEY,
            m::ADD_GRANT_WINDOW_SECONDS,
        );
        if mine > m::ADD_GRANT_PER_USER || all > m::ADD_GRANT_PER_TENANT {
            return Err(m::add_grant_rate_limited());
        }
        let before = self.rights_snapshot(ctx, node).await?;
        rules::check_grant(&*self.authz, &*self.nodes, ctx, node, role).await?;
        let n = self.nodes.get(ctx, node).await?;
        let email = rules::check_grantee(&grantee)?;
        let grantee = match email {
            Some(email) => Grantee::Email { email },
            None => grantee,
        };
        // Hold the tenant's limit lock, so a concurrent `removeMember` either finishes before the
        // membership checks or waits until after the insert, and then ends the grant to the person
        // or to their address (backlog S-53, card PEOPLE).
        let hold = self.tenants.hold_limits(ctx.tenant).await?;
        let write = self.grant_writes.lock().await;
        self.recheck_rights(ctx, node, &before).await?;
        let policy = self.tenants.find(ctx.tenant).await?.policy;
        let caller_role = match ctx.actor.effective_user() {
            Some(u) => self.tenants.role_of(ctx.tenant, u).await?,
            None => None,
        };
        // (a) and (a'), as in the Postgres store.
        let grantee = match grantee {
            Grantee::Email { email } if is_inside(caller_role) => {
                match self.tenants.verified_person(ctx.tenant, &email).await? {
                    Some(id) => Grantee::User { id },
                    None => Grantee::Email { email },
                }
            }
            Grantee::Email { email } => {
                if !policy.allow_guests {
                    return Err(rules::guests_refused());
                }
                Grantee::Email { email }
            }
            other => other,
        };
        match &grantee {
            Grantee::User { id } => {
                // Only people already in the tenant (see the Postgres store).
                let role = self.tenants.role_of(ctx.tenant, *id).await?;
                if role.is_none() {
                    return Err(rules::no_such_user());
                }
                if !is_inside(role) && !policy.allow_guests {
                    return Err(rules::guests_refused());
                }
            }
            // While guests are off, an email grant reaches only the verified email of a person
            // who is already inside the tenant (the same rule as the Postgres store).
            Grantee::Email { email }
                if !policy.allow_guests
                    && !self
                        .tenants
                        .is_verified_member_email(ctx.tenant, email)
                        .await? =>
            {
                return Err(rules::guests_refused());
            }
            _ => {}
        }
        let grant = Grant {
            id: GrantId::new(),
            node_id: node,
            grantee: grantee.clone(),
            role,
            inherited_from: None,
            created_by: ctx.actor,
            created_at: crate::now(),
        };
        {
            let mut st = self.state();
            let same = |g: &&GrantRow| {
                g.tenant == ctx.tenant
                    && g.grant.node_id == node
                    && match (&g.grant.grantee, &grantee) {
                        (Grantee::Email { email: a }, Grantee::Email { email: b }) => {
                            a.eq_ignore_ascii_case(b)
                        }
                        (a, b) => a == b,
                    }
            };
            if st.grants.iter().any(|g| same(&g)) {
                return Err(Error::api(
                    ErrorCode::Conflict,
                    "this grantee already has a grant on the node",
                ));
            }
            st.grants.push(GrantRow {
                tenant: ctx.tenant,
                grant: grant.clone(),
            });
            if let Grantee::User { id } = grantee {
                st.index.push(IndexRow {
                    tenant: ctx.tenant,
                    user: id,
                    node,
                    grant: grant.id,
                    role,
                    shared_by: ctx.actor,
                    shared_at: grant.created_at,
                });
            }
        }
        crate::identity::idempotency::store_committed();
        if let Some(subject) = Self::grant_subject(ctx.tenant, &grant.grantee) {
            self.authz
                .write(vec![RelationshipUpdate::Touch(tuples::grant(
                    node, role, subject,
                ))])
                .await?;
        }
        let change = self.append(
            ctx,
            &n,
            EventType::GrantAdded,
            rules::grant_added_data(grant.id, &grant.grantee, role),
        )?;
        drop(write);
        drop(hold);
        let notified = if notify {
            self.share_mail(ctx, &n, &grant.grantee, role, message.as_deref())
                .await?
        } else {
            false
        };
        Ok(GrantAdded {
            written: Written {
                value: grant,
                change,
            },
            notified,
        })
    }

    async fn update_grant(
        &self,
        ctx: &Context,
        node: NodeId,
        grant: GrantId,
        role: Role,
    ) -> Result<Written<Grant>> {
        rules::refuse_share_links(ctx)?;
        authz::require(&*self.authz, &*self.nodes, ctx, node, Permission::View).await?;
        let n = self.nodes.get(ctx, node).await?;
        let before = self.rights_snapshot(ctx, node).await?;
        let old = self.find_grant(ctx.tenant, node, grant)?;
        rules::check_change(&*self.authz, &*self.nodes, ctx, node, old.role, Some(role)).await?;
        // A person whose removal came first changes no right (card PEOPLE).
        let _limits = self.tenants.hold_limits(ctx.tenant).await?;
        let _write = self.grant_writes.lock().await;
        self.recheck_rights(ctx, node, &before).await?;
        let locked = self.find_grant(ctx.tenant, node, grant)?;
        if locked.role != old.role {
            return Err(rules::rights_changed());
        }
        let mut updated = locked.clone();
        updated.role = role;
        {
            let mut st = self.state();
            for g in st.grants.iter_mut().filter(|g| g.grant.id == grant) {
                g.grant.role = role;
            }
            for i in st.index.iter_mut().filter(|i| i.grant == grant) {
                i.role = role;
            }
        }
        crate::identity::idempotency::store_committed();
        if let Some(subject) = Self::grant_subject(ctx.tenant, &locked.grantee) {
            self.authz
                .write(tuples::change_grant(node, locked.role, role, subject))
                .await?;
        }
        let change = self.append(
            ctx,
            &n,
            EventType::GrantUpdated,
            json!({
                "grant_id": grant, "grantee": locked.grantee,
                "old_role": locked.role, "new_role": role,
            }),
        )?;
        Ok(Written {
            value: updated,
            change,
        })
    }

    async fn remove_grant(
        &self,
        ctx: &Context,
        node: NodeId,
        grant: GrantId,
    ) -> Result<Written<()>> {
        rules::refuse_share_links(ctx)?;
        authz::require(&*self.authz, &*self.nodes, ctx, node, Permission::View).await?;
        let n = self.nodes.get(ctx, node).await?;
        let before = self.rights_snapshot(ctx, node).await?;
        let old = self.find_grant(ctx.tenant, node, grant)?;
        rules::check_change(&*self.authz, &*self.nodes, ctx, node, old.role, None).await?;
        let _limits = self.tenants.hold_limits(ctx.tenant).await?;
        let _write = self.grant_writes.lock().await;
        self.recheck_rights(ctx, node, &before).await?;
        let locked = self.find_grant(ctx.tenant, node, grant)?;
        if locked.role != old.role {
            return Err(rules::rights_changed());
        }
        {
            let mut st = self.state();
            st.grants.retain(|g| g.grant.id != grant);
            st.index.retain(|i| i.grant != grant);
        }
        if let Some(subject) = Self::grant_subject(ctx.tenant, &locked.grantee) {
            self.authz
                .write(vec![RelationshipUpdate::Delete(tuples::grant(
                    node,
                    locked.role,
                    subject,
                ))])
                .await?;
        }
        let change = self.append(
            ctx,
            &n,
            EventType::GrantRemoved,
            json!({ "grant_id": grant, "grantee": locked.grantee, "role": locked.role }),
        )?;
        Ok(Written { value: (), change })
    }

    async fn list_share_links(
        &self,
        ctx: &Context,
        node: NodeId,
        page: PageRequest,
    ) -> Result<Page<ShareLink>> {
        rules::refuse_share_links(ctx)?;
        authz::require(&*self.authz, &*self.nodes, ctx, node, Permission::Share).await?;
        self.nodes.get(ctx, node).await?;
        let after = page
            .cursor
            .as_ref()
            .map(rules::parse_id_cursor)
            .transpose()?;
        let mut items: Vec<ShareLink> = self
            .state()
            .links
            .iter()
            .filter(|l| l.tenant == ctx.tenant && l.link.node_id == node)
            .filter(|l| after.is_none_or(|a| l.link.id.0 > a))
            .map(|l| l.link.clone())
            .collect();
        items.sort_by_key(|l| l.id);
        Ok(page_of(items, page.limit(), |l| l.id.0))
    }

    async fn create_share_link(
        &self,
        ctx: &Context,
        node: NodeId,
        req: NewShareLink,
    ) -> Result<Written<ShareLink>> {
        let before = self.rights_snapshot(ctx, node).await?;
        rules::check_grant(&*self.authz, &*self.nodes, ctx, node, req.role.as_role()).await?;
        let n = self.nodes.get(ctx, node).await?;
        // A removal of the person ends their links (as in the Postgres store).
        let _hold = self.tenants.hold_limits(ctx.tenant).await?;
        let _write = self.grant_writes.lock().await;
        self.recheck_rights(ctx, node, &before).await?;
        let policy = self.tenants.find(ctx.tenant).await?.policy;
        rules::check_new_link(&policy, &req, crate::now())?;
        let token = rules::new_link_token();
        let password_hash = req
            .password
            .as_deref()
            .map(rules::hash_password)
            .transpose()?;
        let link = ShareLink {
            id: ShareLinkId::new(),
            node_id: node,
            role: req.role,
            token: None,
            url: None,
            expires_at: req.expires_at,
            has_password: password_hash.is_some(),
            created_by: ctx.actor,
            created_at: crate::now(),
            revoked_at: None,
        };
        self.state().links.push(LinkRow {
            tenant: ctx.tenant,
            link: link.clone(),
            token_hash: rules::hash_token(&token),
            password_hash,
        });
        self.authz
            .write(vec![RelationshipUpdate::Touch(tuples::share_link(
                node, link.id, link.role,
            ))])
            .await?;
        let change = self.append(
            ctx,
            &n,
            EventType::ShareLinkCreated,
            share_link_created(&link),
        )?;
        let mut value = link;
        value.token = Some(token);
        Ok(Written { value, change })
    }

    async fn revoke_share_link(&self, ctx: &Context, link: ShareLinkId) -> Result<Written<()>> {
        rules::refuse_share_links(ctx)?;
        let row = self
            .state()
            .links
            .iter()
            .find(|l| l.tenant == ctx.tenant && l.link.id == link && l.link.revoked_at.is_none())
            .cloned()
            .ok_or_else(|| Error::not_found("share link"))?;
        let node = row.link.node_id;
        let before = self.rights_snapshot(ctx, node).await?;
        authz::require(&*self.authz, &*self.nodes, ctx, node, Permission::Share).await?;
        let n = self.nodes.get(ctx, node).await?;
        let _hold = self.tenants.hold_limits(ctx.tenant).await?;
        let _write = self.grant_writes.lock().await;
        self.recheck_rights(ctx, node, &before).await?;
        let role = {
            let mut st = self.state();
            let target = st
                .links
                .iter_mut()
                .find(|l| {
                    l.tenant == ctx.tenant
                        && l.link.id == link
                        && l.link.node_id == node
                        && l.link.revoked_at.is_none()
                })
                .ok_or_else(|| Error::not_found("share link"))?;
            target.link.revoked_at = Some(crate::now());
            target.link.role
        };
        self.authz
            .write(vec![RelationshipUpdate::Delete(tuples::share_link(
                node, link, role,
            ))])
            .await?;
        let change = self.append(
            ctx,
            &n,
            EventType::ShareLinkRevoked,
            json!({ "share_link_id": link }),
        )?;
        Ok(Written { value: (), change })
    }

    async fn resolve_share_link(
        &self,
        token: &str,
        password: Option<&str>,
    ) -> Result<(TenantId, Node, ShareLink)> {
        let hash = rules::hash_token(token);
        let row = self
            .state()
            .links
            .iter()
            .find(|l| l.token_hash == hash)
            .cloned()
            .ok_or_else(|| Error::not_found("share link"))?;
        let ctx = rules::link_context(row.tenant, &row.link);
        let policy = self.tenants.find(ctx.tenant).await?.policy;
        if !rules::link_is_open(&policy, &row.link, crate::now()) {
            return Err(Error::not_found("share link"));
        }
        if let Some(phc) = &row.password_hash {
            rules::check_link_password(&hash, phc, password).await?;
        }
        authz::load_request_floor(&*self.freshness, row.tenant).await?;
        let node = self.nodes.get(&ctx, row.link.node_id).await?;
        Ok((row.tenant, node, row.link))
    }

    async fn shared_with_me(&self, ctx: &Context, page: PageRequest) -> Result<Page<SharedItem>> {
        rules::refuse_share_links(ctx)?;
        let Some(user) = ctx.actor.effective_user() else {
            return Ok(Page::empty());
        };
        let after = page
            .cursor
            .as_ref()
            .map(|c| rules::open_shared_cursor(&self.cursor_key(), ctx, c))
            .transpose()?;
        let (mut rows, members_grants): (Vec<IndexRow>, Vec<GrantRow>) = {
            let st = self.state();
            (
                st.index
                    .iter()
                    .filter(|i| i.user == user)
                    .filter(|i| ctx.scope.is_none() || i.tenant == ctx.tenant)
                    .cloned()
                    .collect(),
                st.grants
                    .iter()
                    .filter(|g| g.grant.grantee == Grantee::TenantMembers)
                    .filter(|g| ctx.scope.is_none() || g.tenant == ctx.tenant)
                    .cloned()
                    .collect(),
            )
        };
        // Grants to `tenant#member` are expanded here, from the user's memberships.
        for g in members_grants {
            if is_inside(self.tenants.role_of(g.tenant, user).await?) {
                rows.push(IndexRow {
                    tenant: g.tenant,
                    user,
                    node: g.grant.node_id,
                    grant: g.grant.id,
                    role: g.grant.role,
                    shared_by: g.grant.created_by,
                    shared_at: g.grant.created_at,
                });
            }
        }
        let mut rows = rules::one_per_node(rows, |r| (r.tenant, r.node), |r| r.role);
        rows.sort_by_key(|r| std::cmp::Reverse((r.shared_at, r.node)));
        if let Some((at, node)) = after {
            rows.retain(|r| (r.shared_at, r.node) < (at, node));
        }
        let limit = page.limit() as usize;
        let mut items = Vec::new();
        let mut last = None;
        let mut more = false;
        let mut loaded_floors: HashMap<TenantId, Option<authz::ConsistencyToken>> = HashMap::new();
        for r in rows {
            if items.len() == limit {
                more = true;
                break;
            }
            last = Some((r.shared_at, r.node));
            if authz::in_request() {
                let tok = match loaded_floors.get(&r.tenant) {
                    Some(cached) => cached.clone(),
                    None => {
                        let fetched = self.freshness.tenant_token(r.tenant).await?;
                        loaded_floors.insert(r.tenant, fetched.clone());
                        fetched
                    }
                };
                if let Some(tok) = tok {
                    authz::raise_request_floor(&tok);
                }
            }
            let tctx = Context {
                tenant: r.tenant,
                ..ctx.clone()
            };
            if !authz::in_scope_subtree(&*self.nodes, &tctx, r.node).await? {
                continue;
            }
            match self.nodes.get(&tctx, r.node).await {
                Ok(node) if node.trashed_at.is_none() => items.push(SharedItem {
                    node,
                    tenant_name: self.tenants.find(r.tenant).await?.name,
                    role: r.role,
                    shared_by: r.shared_by,
                    shared_at: r.shared_at,
                }),
                Ok(_) => {}
                Err(Error::Api(e)) if e.code == ErrorCode::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(Page {
            items,
            next_cursor: if more {
                last.map(|(at, n)| rules::seal_shared_cursor(&self.cursor_key(), ctx, at, n))
            } else {
                None
            },
        })
    }

    async fn update_node_sharing(
        &self,
        ctx: &Context,
        node: NodeId,
        editors_can_share: Option<bool>,
        if_revision: Option<i64>,
    ) -> Result<Written<Node>> {
        rules::refuse_share_links(ctx)?;
        let before = self.rights_snapshot(ctx, node).await?;
        authz::require(&*self.authz, &*self.nodes, ctx, node, Permission::Manage).await?;
        let n = self.nodes.get(ctx, node).await?;
        let hold = self.tenants.hold_limits(ctx.tenant).await?;
        let write = self.grant_writes.lock().await;
        self.recheck_rights(ctx, node, &before).await?;
        if if_revision.is_some_and(|r| r != n.revision) {
            return Err(Error::api(
                ErrorCode::PreconditionFailed,
                "the node changed since you read it",
            ));
        }
        let old = self
            .state()
            .editors_can_share
            .insert((ctx.tenant, node), editors_can_share)
            .flatten();
        crate::identity::idempotency::store_committed();
        self.authz
            .write(tuples::editors_can_share(node, editors_can_share))
            .await?;
        let change = self.append(
            ctx,
            &n,
            EventType::NodeSharingUpdated,
            json!({ "old_editors_can_share": old, "new_editors_can_share": editors_can_share }),
        )?;
        drop(write);
        drop(hold);
        let node = self.nodes.get(ctx, node).await?;
        Ok(Written {
            value: node,
            change,
        })
    }
}

/// The data of `share_link.created`.
pub(crate) fn share_link_created(link: &ShareLink) -> serde_json::Value {
    let expires = link.expires_at.map(|t| {
        t.format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
    });
    json!({
        "share_link_id": link.id,
        "role": link.role,
        "expires_at": expires,
        "has_password": link.has_password,
    })
}

/// One page of items sorted by a UUIDv7 key.
pub(crate) fn page_of<T>(mut items: Vec<T>, limit: u32, key: impl Fn(&T) -> uuid::Uuid) -> Page<T> {
    let limit = limit as usize;
    let more = items.len() > limit;
    items.truncate(limit);
    let next_cursor = if more {
        items.last().map(|i| rules::id_cursor(key(i)))
    } else {
        None
    };
    Page { items, next_cursor }
}

/// The user of a user grantee, or the nil UUID.
fn grantee_user(g: &Grantee) -> uuid::Uuid {
    match g {
        Grantee::User { id } => id.0,
        _ => uuid::Uuid::nil(),
    }
}

/// The role of a user in a tenant counts as "inside the tenant" (not a guest).
pub(crate) fn is_inside(role: Option<MemberRole>) -> bool {
    matches!(
        role,
        Some(MemberRole::Member | MemberRole::Admin | MemberRole::Owner)
    )
}

/// The sharing part of `removeMember` and of email binding for the in-memory tenant store (the
/// Postgres tenant store runs the same steps in its own transaction).
#[async_trait]
impl crate::tenants::MemberCleanup for MemorySharingStore {
    /// Removes the user's direct grants in the tenant and revokes the share links that the user
    /// or the user's agents made there. Grants the user made for others stay.
    async fn member_removed(&self, ctx: &Context, user: UserId) -> Result<()> {
        let _write = self.grant_writes.lock().await;
        let tenant = ctx.tenant;
        let me = Grantee::User { id: user };
        let made_by = |a: &Actor| {
            a.on_behalf_of == Some(user)
                || (a.actor.kind == crate::actor::PrincipalKind::User && a.actor.id.0 == user.0)
        };
        let (grants, links) = {
            let mut st = self.state();
            let grants: Vec<Grant> = st
                .grants
                .iter()
                .filter(|g| g.tenant == tenant && g.grant.grantee == me)
                .map(|g| g.grant.clone())
                .collect();
            st.grants
                .retain(|g| !(g.tenant == tenant && g.grant.grantee == me));
            st.index.retain(|r| !(r.tenant == tenant && r.user == user));
            let now = crate::now();
            let mut links = Vec::new();
            for l in st.links.iter_mut().filter(|l| {
                l.tenant == tenant && l.link.revoked_at.is_none() && made_by(&l.link.created_by)
            }) {
                l.link.revoked_at = Some(now);
                links.push(l.link.clone());
            }
            (grants, links)
        };
        let mut updates = Vec::new();
        for g in &grants {
            self.journal.append(
                ctx,
                NewEntry {
                    node_id: Some(g.node_id),
                    revision: None,
                    event: EventType::GrantRemoved,
                    data: json!({ "grant_id": g.id, "grantee": g.grantee, "role": g.role }),
                },
            )?;
            updates.push(RelationshipUpdate::Delete(tuples::grant(
                g.node_id,
                g.role,
                tuples::grant_subject_user(user),
            )));
        }
        for l in &links {
            self.journal.append(
                ctx,
                NewEntry {
                    node_id: Some(l.node_id),
                    revision: None,
                    event: EventType::ShareLinkRevoked,
                    data: json!({ "share_link_id": l.id }),
                },
            )?;
            updates.push(RelationshipUpdate::Delete(tuples::share_link(
                l.node_id, l.id, l.role,
            )));
        }
        if !updates.is_empty() {
            self.authz.write(updates).await?;
        }
        Ok(())
    }

    async fn end_waiting_grants(&self, ctx: &Context, email: &str) -> Result<usize> {
        let _write = self.grant_writes.lock().await;
        let gone: Vec<Grant> = {
            let mut st = self.state();
            let (gone, stay) = std::mem::take(&mut st.grants).into_iter().partition(|g| {
                g.tenant == ctx.tenant
                    && matches!(&g.grant.grantee, Grantee::Email { email: e }
                        if crate::identity::same_email(e, email))
            });
            st.grants = stay;
            let gone: Vec<_> = gone;
            gone.into_iter().map(|g| g.grant).collect()
        };
        for g in &gone {
            self.journal.append(
                ctx,
                NewEntry {
                    node_id: Some(g.node_id),
                    revision: None,
                    event: EventType::GrantRemoved,
                    data: json!({ "grant_id": g.id, "grantee": g.grantee, "role": g.role }),
                },
            )?;
        }
        Ok(gone.len())
    }

    async fn invitation_accepted(&self, ctx: &Context, email: &str, user: UserId) -> Result<()> {
        self.bind_email_grants(ctx.tenant, email, user).await?;
        Ok(())
    }

    /// Binds the email grants of `email` in every tenant (decision 0003-2 (b) and (c)): a
    /// tenant where the user is not a member or guest makes them a guest, only while it allows
    /// guests; otherwise it keeps its email grants.
    async fn verified_email_signed_in(&self, email: &str, user: UserId) -> Result<usize> {
        let mut tenants: Vec<TenantId> = self
            .state()
            .grants
            .iter()
            .filter(|g| matches!(&g.grant.grantee, Grantee::Email { email: e } if crate::identity::same_email(e, email)))
            .map(|g| g.tenant)
            .collect();
        tenants.sort();
        tenants.dedup();
        let mut total = 0;
        for t in tenants {
            let _hold = self.tenants.hold_limits(t).await?;
            // The provider can have changed the address meanwhile (Kimi PEOPLE-R5-1).
            if !self.tenants.holds_address(user, email).await? {
                break;
            }
            let old = self.tenants.role_of(t, user).await?;
            if old.is_none() && !self.tenants.find(t).await?.policy.allow_guests {
                continue;
            }
            let bound = self.bind_email_grants(t, email, user).await?;
            if bound.is_empty() {
                continue;
            }
            if old.is_none() {
                let mut granted_by: Vec<crate::actor::PrincipalRef> = Vec::new();
                for g in &bound {
                    if !granted_by.contains(&g.created_by.actor) {
                        granted_by.push(g.created_by.actor);
                    }
                }
                let ids: Vec<GrantId> = bound.iter().map(|g| g.id).collect();
                self.tenants
                    .add_guest_from_email_grant(
                        t,
                        user,
                        json!({
                            "role": MemberRole::Guest,
                            "via": "email_grant",
                            "grant_ids": ids,
                            "granted_by": granted_by,
                        }),
                    )
                    .await?;
            }
            self.tenants
                .record_email_grants_bound(t, user, json!({ "email_grants_bound": bound.len() }))
                .await?;
            total += bound.len();
        }
        Ok(total)
    }
}
