//! The in-memory [`IssueStore`], over the in-memory node, typed-node and journal stores of the
//! services (as the memory database store does).

use super::store::{
    IssueRow, IssueStore, NewReport, ReportRow, RowFilter, Sort, SortKey, VersionWrite, changed,
    in_trash, issue_created_data, precondition_failed,
};
use crate::actor::Context;
use crate::error::Result;
use crate::ids::{NodeId, TenantId, UserId, VersionId};
use crate::journal::memory::MemoryJournal;
use crate::journal::{ChangeInfo, EventType, NewEntry, Written};
use crate::nodes::NodeKind;
use crate::nodes::memory::MemoryNodeStore;
use crate::providers::store::MemoryTypedNodeStore;
use async_trait::async_trait;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Inner {
    rows: BTreeMap<(TenantId, NodeId), IssueRow>,
    reports: BTreeMap<(TenantId, NodeId), ReportRow>,
}

/// See the module docs.
pub struct MemoryIssueStore {
    nodes: Arc<MemoryNodeStore>,
    typed: Arc<MemoryTypedNodeStore>,
    journal: Arc<MemoryJournal>,
    inner: Mutex<Inner>,
}

impl MemoryIssueStore {
    pub fn new(
        nodes: Arc<MemoryNodeStore>,
        typed: Arc<MemoryTypedNodeStore>,
        journal: Arc<MemoryJournal>,
    ) -> Self {
        Self {
            nodes,
            typed,
            journal,
            inner: Mutex::new(Inner::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The issue node of the tenant (also a trashed one).
    fn issue_node(&self, tenant: TenantId, node: NodeId) -> Option<crate::nodes::Node> {
        self.nodes.peek(node).filter(|n| {
            n.tenant_id == tenant
                && n.kind == NodeKind::Typed
                && n.node_type.as_deref() == Some(super::NODE_TYPE)
        })
    }
}

#[async_trait]
impl IssueStore for MemoryIssueStore {
    async fn insert_created(&self, ctx: &Context, row: &IssueRow) -> Result<bool> {
        let mut inner = self.lock();
        let key = (ctx.tenant, row.node_id);
        if inner.rows.contains_key(&key)
            || !self
                .issue_node(ctx.tenant, row.node_id)
                .is_some_and(|n| n.trashed_at.is_none())
        {
            return Ok(false);
        }
        self.journal.append(
            ctx,
            NewEntry {
                node_id: Some(row.node_id),
                revision: None,
                event: EventType::IssueCreated,
                data: issue_created_data(row),
            },
        )?;
        inner.rows.insert(key, row.clone());
        Ok(true)
    }

    async fn insert_row(&self, row: &IssueRow) -> Result<bool> {
        let mut inner = self.lock();
        let key = (row.tenant_id, row.node_id);
        if inner.rows.contains_key(&key) {
            return Ok(false);
        }
        inner.rows.insert(key, row.clone());
        Ok(true)
    }

    async fn get(&self, tenant: TenantId, node: NodeId) -> Result<Option<IssueRow>> {
        Ok(self.lock().rows.get(&(tenant, node)).cloned())
    }

    async fn is_live(&self, tenant: TenantId, node: NodeId) -> Result<bool> {
        Ok(self
            .issue_node(tenant, node)
            .is_some_and(|n| n.trashed_at.is_none()))
    }

    async fn content(&self, tenant: TenantId, node: NodeId) -> Result<Option<(Value, VersionId)>> {
        let Some(n) = self.issue_node(tenant, node) else {
            return Ok(None);
        };
        let Some(head) = n.head_version else {
            return Ok(None);
        };
        Ok(self.typed.manifest(tenant, head).map(|m| (m, head)))
    }

    async fn app_owner(&self, tenant: TenantId, app: NodeId) -> Result<Option<UserId>> {
        Ok(self
            .nodes
            .peek(app)
            .filter(|n| {
                n.tenant_id == tenant
                    && n.trashed_at.is_none()
                    && n.kind == NodeKind::Typed
                    && n.node_type.as_deref() == Some(crate::apps::NODE_TYPE)
            })
            .map(|n| n.owner_id))
    }

    async fn app_exists(&self, tenant: TenantId, app: NodeId) -> Result<bool> {
        Ok(self.nodes.peek(app).is_some_and(|n| {
            n.tenant_id == tenant
                && n.kind == NodeKind::Typed
                && n.node_type.as_deref() == Some(crate::apps::NODE_TYPE)
        }))
    }

    async fn report(&self, tenant: TenantId, node: NodeId) -> Result<Option<ReportRow>> {
        Ok(self.lock().reports.get(&(tenant, node)).cloned())
    }

    async fn insert_report(&self, tenant: TenantId, node: NodeId, r: NewReport) -> Result<()> {
        let mut inner = self.lock();
        if !inner.rows.contains_key(&(tenant, node)) {
            return Err(super::not_found());
        }
        inner.reports.insert(
            (tenant, node),
            ReportRow {
                reporter: r.reporter,
                reporter_member: r.reporter_member,
                email_given: false,
                choices: r.choices,
                context: r.context,
                screenshot_node_id: None,
                records: r.records,
                raw_copy_hold_until: None,
            },
        );
        Ok(())
    }

    async fn scan(
        &self,
        tenant: TenantId,
        filter: &RowFilter,
        sort: Sort,
        after: Option<&SortKey>,
        limit: usize,
    ) -> Result<Vec<IssueRow>> {
        let rows: Vec<IssueRow> = self
            .lock()
            .rows
            .iter()
            .filter(|((t, _), r)| *t == tenant && filter.matches(r))
            .map(|(_, r)| r.clone())
            .collect();
        let mut rows: Vec<IssueRow> = rows
            .into_iter()
            .filter(|r| {
                self.issue_node(tenant, r.node_id)
                    .is_some_and(|n| n.trashed_at.is_none())
            })
            .filter(|r| after.is_none_or(|a| a.before(&SortKey::of(sort, r))))
            .collect();
        rows.sort_by(|a, b| {
            let (ka, kb) = (SortKey::of(sort, a), SortKey::of(sort, b));
            if ka.before(&kb) {
                std::cmp::Ordering::Less
            } else if kb.before(&ka) {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        });
        rows.truncate(limit);
        Ok(rows)
    }

    async fn write_version(&self, ctx: &Context, w: VersionWrite) -> Result<Written<VersionId>> {
        let mut inner = self.lock();
        let node = self
            .issue_node(ctx.tenant, w.node)
            .ok_or_else(super::not_found)?;
        if node.trashed_at.is_some() {
            return Err(in_trash());
        }
        if w.if_revision.is_some_and(|r| r != node.revision) {
            return Err(precondition_failed());
        }
        if node.head_version != w.expected_head {
            return Err(changed());
        }
        let (bytes, hash) = crate::nodes::typed_manifest_bytes(&w.manifest);
        let version = VersionId::new();
        self.typed.set_desired(
            ctx.tenant,
            w.node,
            version,
            w.manifest.clone(),
            ctx.actor.into(),
        )?;
        let updated = self.nodes.set_head(ctx, w.node, Some(version), 0)?;
        let mut e = self.journal.append(
            ctx,
            NewEntry {
                node_id: Some(w.node),
                revision: Some(updated.revision),
                event: EventType::VersionCreated,
                data: crate::nodes::typed_version_created_data(
                    version,
                    node.head_version,
                    bytes.len(),
                    &hash,
                ),
            },
        )?;
        if let Some((from, to, reason)) = w.status_change {
            e = self.journal.append(
                ctx,
                NewEntry {
                    node_id: Some(w.node),
                    revision: Some(updated.revision),
                    event: EventType::IssueStatusChanged,
                    data: json!({ "from": from, "to": to, "reason": reason }),
                },
            )?;
        }
        // As on Postgres: an existing row keeps its counts and its app link.
        let mut row = w.row;
        if let Some(old) = inner.rows.get(&(ctx.tenant, w.node)) {
            row.app_node_id = old.app_node_id;
            row.occurrences = old.occurrences;
            row.users = old.users;
            row.first_seen_at = old.first_seen_at;
            row.last_seen_at = old.last_seen_at;
            row.first_version_id = old.first_version_id;
        }
        inner.rows.insert((ctx.tenant, w.node), row);
        Ok(Written {
            value: version,
            change: ChangeInfo {
                seq: Some(e.seq),
                actor: e.actor,
                at: e.at,
            },
        })
    }

    async fn remove(&self, tenant: TenantId, node: NodeId) -> Result<()> {
        let mut inner = self.lock();
        inner.reports.remove(&(tenant, node));
        inner.rows.remove(&(tenant, node));
        Ok(())
    }

    async fn app_purged(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        let mut inner = self.lock();
        for ((t, _), r) in inner.rows.iter_mut() {
            if *t == tenant && r.app_node_id == Some(app) {
                r.app_node_id = None;
            }
        }
        Ok(())
    }
}
