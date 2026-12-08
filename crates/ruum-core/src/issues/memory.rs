//! The in-memory [`IssueStore`], over the in-memory node, typed-node and journal stores of the
//! services (as the memory database store does).

use super::reports::raw_copy_gone;
use super::reveal::{
    RevealFieldState, check_reveal_request_against_report, receipt_not_found, reveal_decided_data,
    reveal_requested_data,
};
use super::store::{
    ExpiredHold, FullReportRow, HoldSyncClaim, IssueRow, IssueStore, NewFullReport, NewReport,
    ReportHoldChange, ReportRow, RevealDecisionWrite, RevealRequestRow, RowFilter, Sort, SortKey,
    SweepResult, VersionWrite, changed, in_trash, issue_created_data, precondition_failed,
};
use crate::actor::{Actor, Context};
use crate::error::{Error, Result};
use crate::identity::secret;
use crate::ids::{NodeId, TenantId, UserId, VersionId};
use crate::journal::memory::MemoryJournal;
use crate::journal::{ChangeInfo, EventType, NewEntry, Written};
use crate::mailing::IssueRevealFields;
use crate::nodes::NodeKind;
use crate::nodes::memory::MemoryNodeStore;
use crate::providers::store::MemoryTypedNodeStore;
use async_trait::async_trait;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use time::OffsetDateTime;

#[derive(Default)]
struct Inner {
    rows: BTreeMap<(TenantId, NodeId), IssueRow>,
    reports: BTreeMap<(TenantId, NodeId), FullReportRow>,
    reveal_requests: BTreeMap<(TenantId, NodeId), Vec<RevealRequestRow>>,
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
        Ok(self
            .lock()
            .reports
            .get(&(tenant, node))
            .map(FullReportRow::as_view))
    }

    async fn insert_report(&self, tenant: TenantId, node: NodeId, r: NewReport) -> Result<()> {
        let mut inner = self.lock();
        if !inner.rows.contains_key(&(tenant, node)) {
            return Err(super::not_found());
        }
        inner.reports.insert(
            (tenant, node),
            FullReportRow {
                tenant_id: tenant,
                issue_node_id: node,
                visit_id: r.visit_id,
                reporter: r.reporter,
                reporter_member: r.reporter_member,
                reporter_email: None,
                reporter_email_delete_at: None,
                choices: r.choices,
                context: r.context,
                report_title: String::new(),
                screenshot_node_id: None,
                records: r.records,
                raw_records: json!([]),
                raw_copy_hold_until: None,
                receipt_token_hash: None,
                receipt_expires_at: None,
                revealed: json!({}),
                refused_fields: Vec::new(),
                created_at: crate::now(),
                raw_hold_sync_due: false,
                raw_hold_gen: 0,
                raw_hold_sync_seq: 0,
                raw_hold_sync_fin: 0,
                raw_hold_sync_open: 0,
                raw_hold_sync_open_since: None,
            },
        );
        Ok(())
    }

    async fn insert_full_report(
        &self,
        tenant: TenantId,
        node: NodeId,
        r: NewFullReport,
    ) -> Result<()> {
        let mut inner = self.lock();
        if !inner.rows.contains_key(&(tenant, node)) {
            return Err(super::not_found());
        }
        if let Some(hold) = r.raw_copy_hold_until
            && hold > r.created_at + super::reports::MAX_RAW_COPY_HOLD
        {
            return Err(Error::Internal(
                "raw_copy_hold_until exceeds 30 days from report creation".into(),
            ));
        }
        if !r.reporter_member && r.receipt_token_hash.is_none() {
            return Err(Error::Internal(
                "non-member report requires receipt_token_hash".into(),
            ));
        }
        inner.reports.insert(
            (tenant, node),
            FullReportRow {
                tenant_id: tenant,
                issue_node_id: node,
                visit_id: r.visit_id,
                reporter: r.reporter,
                reporter_member: r.reporter_member,
                reporter_email: r.reporter_email,
                reporter_email_delete_at: r.reporter_email_delete_at,
                choices: r.choices,
                context: r.context,
                report_title: r.report_title,
                screenshot_node_id: r.screenshot_node_id,
                records: r.records,
                raw_records: r.raw_records,
                raw_copy_hold_until: r.raw_copy_hold_until,
                receipt_token_hash: r.receipt_token_hash,
                receipt_expires_at: r.receipt_expires_at,
                revealed: r.revealed,
                refused_fields: r.refused_fields,
                created_at: r.created_at,
                raw_hold_sync_due: false,
                raw_hold_gen: 0,
                raw_hold_sync_seq: 0,
                raw_hold_sync_fin: 0,
                raw_hold_sync_open: 0,
                raw_hold_sync_open_since: None,
            },
        );
        Ok(())
    }

    async fn report_full(&self, tenant: TenantId, node: NodeId) -> Result<Option<FullReportRow>> {
        Ok(self.lock().reports.get(&(tenant, node)).cloned())
    }

    async fn lookup_receipt(
        &self,
        token_hash: &[u8; 32],
        now: OffsetDateTime,
    ) -> Result<Option<(TenantId, NodeId)>> {
        // Compare every stored hash in constant time without short-circuiting so unknown and
        // expired tokens take the same path.
        let inner = self.lock();
        let mut found: Option<(TenantId, NodeId)> = None;
        for ((tenant, node), r) in &inner.reports {
            let hash_matches = r
                .receipt_token_hash
                .as_ref()
                .is_some_and(|h| secret::constant_time_eq(h, token_hash));
            let not_expired = r.receipt_expires_at.is_none_or(|exp| exp > now);
            let live = self
                .issue_node(*tenant, *node)
                .is_some_and(|n| n.trashed_at.is_none());
            if hash_matches && not_expired && live {
                found = Some((*tenant, *node));
            }
        }
        Ok(found)
    }

    async fn list_reveal_requests(
        &self,
        tenant: TenantId,
        issue: NodeId,
    ) -> Result<Vec<RevealRequestRow>> {
        Ok(self
            .lock()
            .reveal_requests
            .get(&(tenant, issue))
            .cloned()
            .unwrap_or_default())
    }

    async fn create_reveal_request(
        &self,
        ctx: &Context,
        req: &RevealRequestRow,
        _mail: Option<(String, IssueRevealFields)>,
    ) -> Result<bool> {
        let mut inner = self.lock();
        let key = (ctx.tenant, req.issue_node_id);
        let report = inner
            .reports
            .get(&key)
            .ok_or_else(super::reveal::not_a_report)?;
        let field_names: Vec<String> = req.fields.keys().cloned().collect();
        check_reveal_request_against_report(report, &field_names, req.created_at)?;
        self.journal.append(
            ctx,
            NewEntry {
                node_id: Some(req.issue_node_id),
                revision: None,
                event: EventType::IssueRevealRequested,
                data: reveal_requested_data(req.id, &field_names),
            },
        )?;
        inner
            .reveal_requests
            .entry(key)
            .or_default()
            .push(req.clone());
        Ok(false)
    }

    async fn apply_reveal_decision(&self, w: RevealDecisionWrite) -> Result<()> {
        let mut inner = self.lock();
        let key = (w.tenant, w.issue_node_id);
        let report = inner.reports.get_mut(&key).ok_or_else(receipt_not_found)?;
        if !w.allowed.is_empty() && !report.raw_copy_hold_until.is_some_and(|t| t > w.now) {
            return Err(raw_copy_gone());
        }
        let choices = match report.choices.as_object_mut() {
            Some(m) => m,
            None => {
                report.choices = json!({});
                report.choices.as_object_mut().unwrap()
            }
        };
        let revealed = match report.revealed.as_object_mut() {
            Some(m) => m,
            None => {
                report.revealed = json!({});
                report.revealed.as_object_mut().unwrap()
            }
        };
        for f in &w.allowed {
            choices.insert(f.clone(), Value::String("include".into()));
            report.refused_fields.retain(|r| r != f);
            if let Some(entry) = w.revealed_entries.get(f) {
                revealed.insert(
                    f.clone(),
                    serde_json::to_value(entry)
                        .map_err(|e| Error::Internal(format!("revealed entry: {e}")))?,
                );
            }
        }
        for f in &w.refused {
            if choices.get(f).and_then(Value::as_str) == Some("include") {
                choices.insert(f.clone(), Value::String("pseudonymise".into()));
            }
            revealed.remove(f);
            if !report.refused_fields.iter().any(|r| r == f) {
                report.refused_fields.push(f.clone());
            }
        }
        if let Some(reqs) = inner.reveal_requests.get_mut(&key) {
            for r in reqs.iter_mut() {
                let targeted = w.request_id == Some(r.id);
                if !targeted && r.decided_at.is_some() {
                    continue;
                }
                for f in &w.allowed {
                    if let Some(st) = r.fields.get_mut(f) {
                        *st = RevealFieldState::Allowed;
                    }
                }
                for f in &w.refused {
                    if let Some(st) = r.fields.get_mut(f) {
                        *st = RevealFieldState::Refused;
                    }
                }
                if r.decided_at.is_none()
                    && r.fields.values().all(|st| *st != RevealFieldState::Pending)
                {
                    r.decided_at = Some(w.now);
                }
            }
        }
        let actor_ctx = Context {
            tenant: w.tenant,
            actor: Actor::issue_receipt(w.issue_node_id),
            scope: None,
            idempotency_key: None,
        };
        self.journal.append(
            &actor_ctx,
            NewEntry {
                node_id: Some(w.issue_node_id),
                revision: None,
                event: EventType::IssueRevealDecided,
                data: reveal_decided_data(w.request_id, &w.allowed, &w.refused),
            },
        )?;
        Ok(())
    }

    async fn sweep_reports(&self, now: OffsetDateTime) -> Result<SweepResult> {
        let mut inner = self.lock();
        let mut emails_deleted = 0u64;
        let mut expired_holds = Vec::new();
        let app_ids: BTreeMap<(TenantId, NodeId), Option<NodeId>> = inner
            .rows
            .iter()
            .map(|(k, r)| (*k, r.app_node_id))
            .collect();
        for ((tenant, issue), r) in inner.reports.iter_mut() {
            if r.reporter_email.is_some() && r.reporter_email_delete_at.is_some_and(|t| t <= now) {
                r.reporter_email = None;
                r.reporter_email_delete_at = None;
                emails_deleted += 1;
            }
            if r.raw_copy_hold_until.is_some_and(|t| t <= now) {
                r.raw_copy_hold_until = None;
                expired_holds.push(ExpiredHold {
                    tenant_id: *tenant,
                    app_node_id: app_ids.get(&(*tenant, *issue)).copied().flatten(),
                    issue_node_id: *issue,
                    visit_id: r.visit_id.clone(),
                });
            }
        }
        let due_syncs = inner
            .reports
            .iter()
            .filter(|(_, r)| r.raw_hold_sync_due)
            .filter_map(|(k, r)| {
                let row = inner.rows.get(k)?;
                Some((row.app_node_id, row.status, r.clone()))
            })
            .take(100)
            .collect();
        Ok(SweepResult {
            emails_deleted,
            expired_holds,
            due_syncs,
        })
    }

    async fn claim_hold_sync(
        &self,
        tenant: TenantId,
        node: NodeId,
        now: OffsetDateTime,
    ) -> Result<Option<HoldSyncClaim>> {
        let mut inner = self.lock();
        let Some((app, status)) = inner
            .rows
            .get(&(tenant, node))
            .map(|r| (r.app_node_id, r.status))
        else {
            return Ok(None);
        };
        let Some(r) = inner.reports.get_mut(&(tenant, node)) else {
            return Ok(None);
        };
        r.raw_hold_sync_seq += 1;
        let abandoned = r
            .raw_hold_sync_open_since
            .is_some_and(|t| t < now - super::reports::ABANDONED_SYNC);
        if r.raw_hold_sync_open == 0 || abandoned {
            r.raw_hold_sync_open_since = Some(now);
        }
        r.raw_hold_sync_open = if abandoned {
            1
        } else {
            r.raw_hold_sync_open + 1
        };
        Ok(Some(HoldSyncClaim {
            app,
            status,
            report: r.clone(),
            ticket: r.raw_hold_sync_seq,
            finished_before: r.raw_hold_sync_fin,
        }))
    }

    async fn finish_hold_sync(&self, claim: &HoldSyncClaim, applied: bool) -> Result<()> {
        let key = (claim.report.tenant_id, claim.report.issue_node_id);
        if let Some(r) = self.lock().reports.get_mut(&key) {
            r.raw_hold_sync_due = !(applied
                && r.raw_hold_gen == claim.report.raw_hold_gen
                && r.raw_hold_sync_seq == claim.ticket
                && r.raw_hold_sync_fin == claim.finished_before
                && r.raw_hold_sync_open == 1);
            r.raw_hold_sync_fin += 1;
            if r.raw_hold_sync_open <= 1 {
                r.raw_hold_sync_open_since = None;
            }
            r.raw_hold_sync_open = (r.raw_hold_sync_open - 1).max(0);
        }
        Ok(())
    }

    async fn app_name(&self, tenant: TenantId, app: NodeId) -> Result<Option<String>> {
        Ok(self
            .nodes
            .peek(app)
            .filter(|n| {
                n.tenant_id == tenant
                    && n.kind == NodeKind::Typed
                    && n.node_type.as_deref() == Some(crate::apps::NODE_TYPE)
            })
            .map(|n| n.name))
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
        if let Some(hold) = w.report_hold
            && let Some(r) = inner.reports.get_mut(&(ctx.tenant, w.node))
        {
            match hold {
                ReportHoldChange::Close { delete_email_at } => {
                    r.raw_copy_hold_until = None;
                    r.raw_hold_sync_due = true;
                    r.raw_hold_gen += 1;
                    if r.reporter_email.is_some() {
                        r.reporter_email_delete_at = Some(delete_email_at);
                    }
                }
                ReportHoldChange::Reopen { hold_until } => {
                    r.reporter_email_delete_at = None;
                    r.raw_hold_sync_due = true;
                    r.raw_hold_gen += 1;
                    r.raw_copy_hold_until = hold_until;
                }
            }
        }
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
        inner.reveal_requests.remove(&(tenant, node));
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
