//! In-memory publication store for unit tests and the memory testkit backend.

use super::{
    Audience, ItemKind, PublicationCleanup, PublicationItem, PublicationRow, PublicationStore,
    PublishedDatabase, app_access_plan, next_app_settings, publication_changed_data, tuple_diff,
};
use crate::actor::Context;
use crate::apps::settings::Access;
use crate::apps::store::{AppStore, settings_changed_data};
use crate::authz::{Authz, RelationshipUpdate};
use crate::error::Result;
use crate::ids::{NodeId, TenantId, UserId};
use crate::journal::memory::MemoryJournal;
use crate::journal::{ChangeInfo, EventType, NewEntry};
use crate::nodes::NodeStore;
use crate::nodes::memory::MemoryNodeStore;
use async_trait::async_trait;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// In-memory `project_publications` store.
pub struct MemoryPublicationStore {
    rows: Mutex<HashMap<(TenantId, NodeId), PublicationRow>>,
    /// Held across a whole write (a save or a move/trash cleanup), so the read of the old row,
    /// the app access reads and the write are one step (Kimi review of V-1a, 3). The node store
    /// calls the cleanup while it holds its own write lock; a save never takes that lock, so the
    /// order is always node store first, then this one.
    writes: tokio::sync::Mutex<()>,
    nodes: Arc<MemoryNodeStore>,
    apps: Arc<dyn AppStore>,
    authz: Arc<dyn Authz>,
    journal: Arc<MemoryJournal>,
}

impl MemoryPublicationStore {
    pub fn new(
        nodes: Arc<MemoryNodeStore>,
        apps: Arc<dyn AppStore>,
        authz: Arc<dyn Authz>,
        journal: Arc<MemoryJournal>,
    ) -> Self {
        Self {
            rows: Mutex::new(HashMap::new()),
            writes: tokio::sync::Mutex::new(()),
            nodes,
            apps,
            authz,
            journal,
        }
    }

    async fn read_app_access(
        &self,
        tenant: TenantId,
        ids: impl IntoIterator<Item = NodeId>,
    ) -> Result<HashMap<NodeId, Access>> {
        let mut out = HashMap::new();
        for id in ids {
            if let Some(row) = self.apps.get_app(tenant, id).await? {
                out.insert(id, row.settings.access);
            }
        }
        Ok(out)
    }

    async fn apply_app_access_changes(
        &self,
        ctx: &Context,
        changes: Vec<(NodeId, Access)>,
    ) -> Result<()> {
        for (app_id, target) in changes {
            for _ in 0..4 {
                let Some(row) = self.apps.get_app(ctx.tenant, app_id).await? else {
                    break;
                };
                if row.settings.access == target {
                    break;
                }
                let next = next_app_settings(&row.settings, target);
                let data = settings_changed_data(&["access"], &next);
                if self
                    .apps
                    .update_settings(ctx, app_id, &row.settings, &next, data)
                    .await?
                    .is_some()
                {
                    break;
                }
            }
        }
        Ok(())
    }

    async fn remove_items_from_publications(
        &self,
        ctx: &Context,
        affected: Vec<(NodeId, bool, HashSet<NodeId>)>,
    ) -> Result<Vec<RelationshipUpdate>> {
        if affected.is_empty() {
            return Ok(Vec::new());
        }
        // Gather every app ID that might need its access restored.
        let mut app_ids = HashSet::new();
        {
            let map = self.rows.lock().expect("publication lock");
            for (proj, _, _) in &affected {
                if let Some(row) = map.get(&(ctx.tenant, *proj)) {
                    for item in &row.items {
                        if item.kind == ItemKind::App {
                            app_ids.insert(item.node_id);
                        }
                    }
                }
            }
        }
        let current_access = self.read_app_access(ctx.tenant, app_ids).await?;

        let mut all_updates = Vec::new();
        let mut all_access_changes = Vec::new();
        let mut journal_events = Vec::new();
        let now = crate::now();
        {
            let mut map = self.rows.lock().expect("publication lock");
            for (project_id, clear_all, remove_set) in affected {
                let Some(old) = map.get(&(ctx.tenant, project_id)).cloned() else {
                    continue;
                };
                let new_items: Vec<PublicationItem> = if clear_all {
                    Vec::new()
                } else {
                    old.items
                        .iter()
                        .filter(|i| !remove_set.contains(&i.node_id))
                        .cloned()
                        .collect()
                };
                let new_audience = if clear_all || new_items.is_empty() {
                    Audience::Private
                } else {
                    old.audience
                };
                if new_audience == old.audience && new_items == old.items {
                    continue;
                }
                let others: Vec<PublicationRow> = map
                    .values()
                    .filter(|r| r.tenant_id == ctx.tenant && r.project_node_id != project_id)
                    .cloned()
                    .collect();
                let updates =
                    tuple_diff(old.audience, &old.items, new_audience, &new_items, &others);
                let (new_prev, changes) = app_access_plan(
                    old.audience,
                    &old.items,
                    &old.app_previous_access,
                    new_audience,
                    &new_items,
                    &others,
                    &current_access,
                );
                all_updates.extend(updates);
                all_access_changes.extend(changes);
                let data = publication_changed_data(new_audience, &new_items);
                journal_events.push((project_id, data));
                map.insert(
                    (ctx.tenant, project_id),
                    PublicationRow {
                        tenant_id: ctx.tenant,
                        project_node_id: project_id,
                        audience: new_audience,
                        items: new_items,
                        app_previous_access: new_prev,
                        updated_by: ctx.actor.effective_user(),
                        updated_at: now,
                    },
                );
            }
        }

        self.apply_app_access_changes(ctx, all_access_changes)
            .await?;
        for (project_id, data) in journal_events {
            self.journal.append(
                ctx,
                NewEntry {
                    node_id: Some(project_id),
                    revision: None,
                    event: EventType::ProjectPublicationChanged,
                    data,
                },
            )?;
        }
        // The tuples change here, under the write lock, not later in the node store's `relate`:
        // a save that runs after this cleanup must never have its tuple undone by an older
        // cleanup write (Kimi re-check of V-1a, 1).
        if !all_updates.is_empty() {
            self.authz.write(all_updates).await?;
        }
        Ok(Vec::new())
    }
}

#[async_trait]
impl PublicationStore for MemoryPublicationStore {
    async fn get(&self, tenant: TenantId, project: NodeId) -> Result<Option<PublicationRow>> {
        Ok(self
            .rows
            .lock()
            .expect("publication lock")
            .get(&(tenant, project))
            .cloned())
    }

    async fn signed_in_lists(&self, tenant: TenantId, node: NodeId) -> Result<bool> {
        Ok(self
            .rows
            .lock()
            .expect("publication lock")
            .iter()
            .any(|((t, _), r)| {
                *t == tenant
                    && r.audience == Audience::SignedIn
                    && r.items
                        .iter()
                        .any(|i| i.node_id == node && i.kind == ItemKind::App)
            }))
    }

    async fn published_database(
        &self,
        tenant: TenantId,
        database: NodeId,
        signed_in: bool,
    ) -> Result<Option<PublishedDatabase>> {
        let map = self.rows.lock().expect("publication lock");
        let mut public_tables = BTreeSet::new();
        let mut signed_in_tables = BTreeSet::new();
        for ((t, _), r) in map.iter() {
            if *t != tenant {
                continue;
            }
            let target = match r.audience {
                Audience::Public => &mut public_tables,
                Audience::SignedIn if signed_in => &mut signed_in_tables,
                _ => continue,
            };
            for item in &r.items {
                if item.node_id == database
                    && item.kind == ItemKind::Database
                    && let Some(schema) = &item.public_schema
                {
                    for entry in schema {
                        target.insert(entry.clone());
                    }
                }
            }
        }
        if public_tables.is_empty() && signed_in_tables.is_empty() {
            return Ok(None);
        }
        Ok(Some(PublishedDatabase {
            public_tables: public_tables.into_iter().collect(),
            signed_in_tables: signed_in_tables.into_iter().collect(),
        }))
    }

    async fn save(
        &self,
        ctx: &Context,
        project: NodeId,
        if_revision: Option<i64>,
        audience: Audience,
        items: Vec<PublicationItem>,
        updated_by: UserId,
    ) -> Result<(PublicationRow, i64, ChangeInfo)> {
        let _w = self.writes.lock().await;
        // Check the public-apps approval again under the lock: a revocation sets the flag first
        // and then closes the publications under this lock, so a save that passed the service's
        // check before the revocation either runs before the closing or is refused here
        // (T-199, module docs "A revoked approval").
        if audience != Audience::Private
            && !self
                .apps
                .tenant_settings(ctx.tenant)
                .await?
                .is_some_and(|t| t.public_apps_approved)
        {
            return Err(super::public_apps_not_allowed());
        }
        // Check again under the lock that each item is live and inside the project folder: a
        // move or trash that landed after the service's checks has run its cleanup already (it
        // takes the same lock), so the item must not be published now (Kimi review of V-1a, 1).
        for (idx, item) in items.iter().enumerate() {
            let node = self.nodes.get(ctx, item.node_id).await?;
            if node.trashed_at.is_some() {
                return Err(crate::nodes::rules::node_not_found());
            }
            if !self
                .nodes
                .ancestors(ctx, item.node_id)
                .await?
                .contains(&project)
            {
                return Err(super::item_not_publishable(
                    idx,
                    "the item is not inside this project folder",
                ));
            }
        }
        // Check and bump the project folder's revision atomically under the node store lock.
        let revision = self
            .nodes
            .bump_revision_if_matches(ctx, project, if_revision)?;

        let old = self
            .rows
            .lock()
            .expect("publication lock")
            .get(&(ctx.tenant, project))
            .cloned();
        let old_audience = old.as_ref().map_or(Audience::Private, |r| r.audience);
        let old_items = old.as_ref().map_or_else(Vec::new, |r| r.items.clone());
        let old_prev = old
            .as_ref()
            .map_or_else(BTreeMap::new, |r| r.app_previous_access.clone());

        let app_ids: HashSet<NodeId> = old_items
            .iter()
            .chain(items.iter())
            .filter(|i| i.kind == ItemKind::App)
            .map(|i| i.node_id)
            .collect();
        let current_access = self.read_app_access(ctx.tenant, app_ids).await?;

        let now = crate::now();
        let (row, updates, access_changes) = {
            let mut map = self.rows.lock().expect("publication lock");
            let others: Vec<PublicationRow> = map
                .values()
                .filter(|r| r.tenant_id == ctx.tenant && r.project_node_id != project)
                .cloned()
                .collect();
            let updates = tuple_diff(old_audience, &old_items, audience, &items, &others);
            let (new_prev, access_changes) = app_access_plan(
                old_audience,
                &old_items,
                &old_prev,
                audience,
                &items,
                &others,
                &current_access,
            );
            let row = PublicationRow {
                tenant_id: ctx.tenant,
                project_node_id: project,
                audience,
                items,
                app_previous_access: new_prev,
                updated_by: Some(updated_by),
                updated_at: now,
            };
            map.insert((ctx.tenant, project), row.clone());
            (row, updates, access_changes)
        };

        self.apply_app_access_changes(ctx, access_changes).await?;
        if !updates.is_empty() {
            self.authz.write(updates).await?;
        }
        let data = publication_changed_data(row.audience, &row.items);
        let entry = self.journal.append(
            ctx,
            NewEntry {
                node_id: Some(project),
                revision: Some(revision),
                event: EventType::ProjectPublicationChanged,
                data,
            },
        )?;
        let change = ChangeInfo {
            seq: Some(entry.seq),
            actor: ctx.actor,
            at: entry.at,
        };
        Ok((row, revision, change))
    }
}

#[async_trait]
impl PublicationCleanup for MemoryPublicationStore {
    async fn on_moved(
        &self,
        ctx: &Context,
        moved_subtree: &[NodeId],
        ancestors_of: &HashMap<NodeId, Vec<NodeId>>,
    ) -> Result<Vec<RelationshipUpdate>> {
        let _w = self.writes.lock().await;
        let moved_set: HashSet<NodeId> = moved_subtree.iter().copied().collect();
        let affected: Vec<(NodeId, bool, HashSet<NodeId>)> = {
            let map = self.rows.lock().expect("publication lock");
            map.values()
                .filter(|r| {
                    r.tenant_id == ctx.tenant
                        && (r.audience != Audience::Private || !r.items.is_empty())
                })
                .filter_map(|r| {
                    let escaped: HashSet<NodeId> = r
                        .items
                        .iter()
                        .filter(|item| moved_set.contains(&item.node_id))
                        .filter(|item| {
                            !ancestors_of
                                .get(&item.node_id)
                                .is_some_and(|anc| anc.contains(&r.project_node_id))
                        })
                        .map(|item| item.node_id)
                        .collect();
                    if escaped.is_empty() {
                        None
                    } else {
                        Some((r.project_node_id, false, escaped))
                    }
                })
                .collect()
        };
        self.remove_items_from_publications(ctx, affected).await
    }

    async fn on_trashed(
        &self,
        ctx: &Context,
        trashed_ids: &[NodeId],
    ) -> Result<Vec<RelationshipUpdate>> {
        let _w = self.writes.lock().await;
        let trashed_set: HashSet<NodeId> = trashed_ids.iter().copied().collect();
        let affected: Vec<(NodeId, bool, HashSet<NodeId>)> = {
            let map = self.rows.lock().expect("publication lock");
            map.values()
                .filter(|r| {
                    r.tenant_id == ctx.tenant
                        && (r.audience != Audience::Private || !r.items.is_empty())
                })
                .filter_map(|r| {
                    if trashed_set.contains(&r.project_node_id) {
                        Some((r.project_node_id, true, HashSet::new()))
                    } else {
                        let gone: HashSet<NodeId> = r
                            .items
                            .iter()
                            .filter(|item| trashed_set.contains(&item.node_id))
                            .map(|item| item.node_id)
                            .collect();
                        if gone.is_empty() {
                            None
                        } else {
                            Some((r.project_node_id, false, gone))
                        }
                    }
                })
                .collect()
        };
        self.remove_items_from_publications(ctx, affected).await
    }

    async fn on_public_apps_revoked(&self, ctx: &Context) -> Result<()> {
        let _w = self.writes.lock().await;
        let affected: Vec<(NodeId, bool, HashSet<NodeId>)> = {
            let map = self.rows.lock().expect("publication lock");
            map.values()
                .filter(|r| {
                    r.tenant_id == ctx.tenant
                        && (r.audience != Audience::Private || !r.items.is_empty())
                })
                .map(|r| (r.project_node_id, true, HashSet::new()))
                .collect()
        };
        self.remove_items_from_publications(ctx, affected).await?;
        Ok(())
    }

    fn on_purged(&self, tenant: TenantId, purged_ids: &[NodeId]) {
        let purged_set: HashSet<NodeId> = purged_ids.iter().copied().collect();
        let mut map = self.rows.lock().expect("publication lock");
        map.retain(|(t, proj), _| *t != tenant || !purged_set.contains(proj));
    }
}
