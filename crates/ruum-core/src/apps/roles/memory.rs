//! The in-memory [`RoleStore`]. One lock over all rows; each method reads and writes only the
//! rows of its tenant. The engine is written after the row; when the engine refuses, the row
//! and the journal entry are not kept (the rollback of the Postgres transaction).

use super::*;
use crate::journal::{ChangeInfo, EventType, NewEntry, memory::MemoryJournal};
use std::sync::Mutex;

/// The in-memory store. With a journal, writes append their entries there.
pub struct MemoryRoleStore {
    journal: Option<Arc<MemoryJournal>>,
    rows: Mutex<BTreeMap<(TenantId, Uuid), RoleGrant>>,
    /// Held across each whole change (rows, tuples, journal), so a bind never brings back a grant
    /// that was removed meanwhile (Kimi PEOPLE-R5-3). Taken after the limit lock and
    /// `NodeStore::hold_writes`.
    changes: tokio::sync::Mutex<()>,
    stores: std::sync::OnceLock<(
        Arc<dyn crate::tenants::TenantStore>,
        Arc<dyn crate::nodes::NodeStore>,
    )>,
}

impl MemoryRoleStore {
    pub fn new(journal: Option<Arc<MemoryJournal>>) -> Self {
        Self {
            journal,
            rows: Mutex::new(BTreeMap::new()),
            changes: tokio::sync::Mutex::new(()),
            stores: std::sync::OnceLock::new(),
        }
    }

    fn rows(&self) -> std::sync::MutexGuard<'_, BTreeMap<(TenantId, Uuid), RoleGrant>> {
        self.rows.lock().expect("role store lock")
    }

    fn change(
        &self,
        ctx: &Context,
        app: NodeId,
        event: EventType,
        data: Value,
    ) -> Result<ChangeInfo> {
        match &self.journal {
            Some(j) => {
                let e = j.append(
                    ctx,
                    NewEntry {
                        node_id: Some(app),
                        revision: None,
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
            None => Ok(ChangeInfo {
                seq: None,
                actor: ctx.actor,
                at: crate::now(),
            }),
        }
    }
}

/// The same grantee (the unique index of `app_role_grants`; emails case-insensitive).
fn same_grantee(a: &Grantee, b: &Grantee) -> bool {
    match (a, b) {
        (Grantee::User { id: x }, Grantee::User { id: y }) => x == y,
        (Grantee::Email { email: x }, Grantee::Email { email: y }) => {
            crate::identity::same_email(x, y)
        }
        (Grantee::TenantMembers, Grantee::TenantMembers) => true,
        _ => false,
    }
}

#[async_trait]
impl RoleStore for MemoryRoleStore {
    fn set_stores(
        &self,
        tenants: Arc<dyn crate::tenants::TenantStore>,
        nodes: Arc<dyn crate::nodes::NodeStore>,
    ) {
        let _ = self.stores.set((tenants, nodes));
    }

    async fn add(
        &self,
        ctx: &Context,
        authz: &dyn Authz,
        grant: NewRoleGrant,
    ) -> Result<Written<RoleGrant>> {
        let _change = self.changes.lock().await;
        let grantee = grant.stored_grantee();
        let row = RoleGrant {
            tenant_id: ctx.tenant,
            id: grant.id,
            app_id: grant.app_id,
            role: grant.role,
            grantee,
            granted_by: ctx.actor,
            created_at: crate::now(),
        };
        {
            // Check and reserve under one lock (the unique index of the table).
            let mut rows = self.rows();
            if rows.values().any(|g| {
                g.tenant_id == ctx.tenant
                    && g.app_id == row.app_id
                    && g.role == row.role
                    && same_grantee(&g.grantee, &row.grantee)
            }) {
                return Err(duplicate());
            }
            rows.insert((ctx.tenant, row.id), row.clone());
        }
        let written = async {
            if let Some(t) = row.tuple() {
                authz.write(vec![RelationshipUpdate::Touch(t)]).await?;
            }
            self.change(ctx, row.app_id, EventType::AppRoleGranted, event_data(&row))
        }
        .await;
        let change = match written {
            Ok(c) => c,
            Err(e) => {
                self.rows().remove(&(ctx.tenant, row.id));
                return Err(e);
            }
        };
        Ok(Written { value: row, change })
    }

    async fn add_checked(
        &self,
        ctx: &Context,
        authz: &dyn Authz,
        grant: NewRoleGrant,
    ) -> Result<Written<RoleGrant>> {
        let Some((tenants, nodes)) = self.stores.get() else {
            return self.add(ctx, authz, grant).await;
        };
        // Hold the tenant's limit lock so a concurrent `removeMember` either finishes before these
        // checks or waits until after this insert, and then ends the grant to the person or to
        // their address (backlog S-53, card PEOPLE).
        let _hold = tenants.hold_limits(ctx.tenant).await?;
        let _writes = nodes.hold_writes().await;
        if nodes.is_trashed(ctx, grant.app_id).await? {
            return Err(Error::not_found("app"));
        }
        if let Some(u) = ctx.actor.effective_user()
            && tenants.role_of(ctx.tenant, u).await?.is_none()
        {
            return Err(Error::not_found("tenant"));
        }
        if let Grantee::User { id } = &grant.grantee {
            match tenants.role_of(ctx.tenant, *id).await? {
                None => return Err(crate::sharing::rules::no_such_user()),
                Some(MemberRole::Guest) => {
                    if !tenants.find(ctx.tenant).await?.policy.allow_guests {
                        return Err(crate::sharing::rules::guests_refused());
                    }
                }
                Some(_) => {}
            }
        }
        self.add(ctx, authz, grant).await
    }

    async fn get(&self, tenant: TenantId, app: NodeId, id: Uuid) -> Result<Option<RoleGrant>> {
        Ok(self
            .rows()
            .get(&(tenant, id))
            .filter(|g| g.app_id == app)
            .cloned())
    }

    async fn remove(
        &self,
        ctx: &Context,
        authz: &dyn Authz,
        app: NodeId,
        id: Uuid,
    ) -> Result<Option<Written<RoleGrant>>> {
        let _change = self.changes.lock().await;
        let Some(row) = self.get(ctx.tenant, app, id).await? else {
            return Ok(None);
        };
        if let Some(t) = row.tuple() {
            authz.write(vec![RelationshipUpdate::Delete(t)]).await?;
        }
        let change = self.change(ctx, app, EventType::AppRoleRevoked, event_data(&row))?;
        self.rows().remove(&(ctx.tenant, id));
        Ok(Some(Written { value: row, change }))
    }

    async fn list(
        &self,
        tenant: TenantId,
        app: NodeId,
        role: Option<&str>,
        page: PageRequest,
    ) -> Result<Page<RoleGrant>> {
        let after = page.cursor.as_ref().map(parse_grant_cursor).transpose()?;
        let limit = page.limit() as usize;
        let mut items: Vec<RoleGrant> = self
            .rows()
            .values()
            .filter(|g| {
                g.tenant_id == tenant
                    && g.app_id == app
                    && role.is_none_or(|r| g.role == r)
                    && after.is_none_or(|a| g.id > a)
            })
            .cloned()
            .collect();
        items.sort_by_key(|g| g.id);
        let next_cursor = if items.len() > limit {
            items.truncate(limit);
            items.last().map(|g| grant_cursor(g.id))
        } else {
            None
        };
        Ok(Page { items, next_cursor })
    }

    async fn counts(&self, tenant: TenantId, app: NodeId) -> Result<BTreeMap<String, u32>> {
        let mut out = BTreeMap::new();
        for g in self.rows().values() {
            if g.tenant_id == tenant && g.app_id == app {
                *out.entry(g.role.clone()).or_insert(0) += 1;
            }
        }
        Ok(out)
    }

    async fn tenants_with_email(&self, email: &str) -> Result<Vec<TenantId>> {
        let mut tenants: Vec<TenantId> = self
            .rows()
            .values()
            .filter(|g| {
                matches!(&g.grantee, Grantee::Email { email: e } if crate::identity::same_email(e, email))
            })
            .map(|g| g.tenant_id)
            .collect();
        tenants.sort();
        tenants.dedup();
        Ok(tenants)
    }

    async fn bind_email(
        &self,
        ctx: &Context,
        authz: &dyn Authz,
        email: &str,
        user: UserId,
    ) -> Result<usize> {
        Ok(self
            .bind_email_details(ctx, authz, email, user)
            .await?
            .count())
    }

    async fn bind_email_details(
        &self,
        ctx: &Context,
        authz: &dyn Authz,
        email: &str,
        user: UserId,
    ) -> Result<BoundRoleGrants> {
        // The apps and the grants stay as they are until the tuples are written.
        let (left, _writes) = match self.stores.get() {
            Some((tenants, nodes)) => (
                tenants.left_at(ctx.tenant, user).await?,
                nodes.hold_writes().await,
            ),
            None => (None, None),
        };
        let _change = self.changes.lock().await;
        let mut email_grants: Vec<RoleGrant> = self
            .rows()
            .values()
            .filter(|g| {
                g.tenant_id == ctx.tenant
                    && matches!(&g.grantee, Grantee::Email { email: e }
                        if crate::identity::same_email(e, email))
            })
            .cloned()
            .collect();
        email_grants.sort_by_key(|g| g.id);
        let mut bound = BoundRoleGrants::default();
        for g in email_grants {
            // A grant on an app in the trash waits for the restore, and one of before the
            // person's last removal never binds to them (as in the Postgres store).
            if left.is_some_and(|l| g.created_at <= l) {
                continue;
            }
            if let Some((_, nodes)) = self.stores.get()
                && nodes.is_trashed(ctx, g.app_id).await.unwrap_or(true)
            {
                continue;
            }
            bound.grant_ids.push(g.id);
            if !bound.granted_by.contains(&g.granted_by.actor) {
                bound.granted_by.push(g.granted_by.actor);
            }
            let held = self.rows().values().any(|o| {
                o.tenant_id == ctx.tenant
                    && o.app_id == g.app_id
                    && o.role == g.role
                    && o.grantee == Grantee::User { id: user }
            });
            if held {
                self.change(ctx, g.app_id, EventType::AppRoleRevoked, event_data(&g))?;
                self.rows().remove(&(ctx.tenant, g.id));
            } else {
                let mut b = g.clone();
                b.grantee = Grantee::User { id: user };
                if let Some(t) = b.tuple() {
                    authz.write(vec![RelationshipUpdate::Touch(t)]).await?;
                }
                self.change(ctx, g.app_id, EventType::AppRoleRevoked, event_data(&g))?;
                self.change(ctx, g.app_id, EventType::AppRoleGranted, event_data(&b))?;
                self.rows().insert((ctx.tenant, b.id), b);
            }
        }
        Ok(bound)
    }

    async fn remove_email(&self, ctx: &Context, email: &str) -> Result<usize> {
        let _change = self.changes.lock().await;
        let gone: Vec<RoleGrant> = self
            .rows()
            .values()
            .filter(|g| {
                g.tenant_id == ctx.tenant
                    && matches!(&g.grantee, Grantee::Email { email: e }
                        if crate::identity::same_email(e, email))
            })
            .cloned()
            .collect();
        for g in &gone {
            self.change(ctx, g.app_id, EventType::AppRoleRevoked, event_data(g))?;
            self.rows().remove(&(ctx.tenant, g.id));
        }
        Ok(gone.len())
    }

    async fn remove_user(&self, ctx: &Context, authz: &dyn Authz, user: UserId) -> Result<usize> {
        let _change = self.changes.lock().await;
        let me = Grantee::User { id: user };
        let gone: Vec<RoleGrant> = self
            .rows()
            .values()
            .filter(|g| g.tenant_id == ctx.tenant && g.grantee == me)
            .cloned()
            .collect();
        let updates: Vec<RelationshipUpdate> = gone
            .iter()
            .filter_map(RoleGrant::tuple)
            .map(RelationshipUpdate::Delete)
            .collect();
        if !updates.is_empty() {
            authz.write(updates).await?;
        }
        for g in &gone {
            self.change(ctx, g.app_id, EventType::AppRoleRevoked, event_data(g))?;
            self.rows().remove(&(ctx.tenant, g.id));
        }
        Ok(gone.len())
    }

    async fn remove_app(
        &self,
        tenant: TenantId,
        authz: &dyn Authz,
        app: NodeId,
        also: Vec<RelationshipUpdate>,
    ) -> Result<usize> {
        let _change = self.changes.lock().await;
        let gone: Vec<RoleGrant> = self
            .rows()
            .values()
            .filter(|g| g.tenant_id == tenant && g.app_id == app)
            .cloned()
            .collect();
        let mut updates: Vec<RelationshipUpdate> = gone
            .iter()
            .filter_map(RoleGrant::tuple)
            .map(RelationshipUpdate::Delete)
            .collect();
        updates.extend(also);
        let updates = without_repeats(updates);
        if !updates.is_empty() {
            authz.write(updates).await?;
        }
        let mut rows = self.rows();
        for g in &gone {
            rows.remove(&(tenant, g.id));
        }
        Ok(gone.len())
    }
}
