//! The in-memory [`IssueStore`], over the in-memory node, typed-node and journal stores of the
//! services (as the memory database store does).

use super::reports::raw_copy_gone;
use super::reveal::{
    RevealFieldState, check_not_asked, check_reveal_request_against_report, receipt_not_found,
    reveal_decided_data, reveal_requested_data,
};
use super::store::{
    ExpiredHold, FullReportRow, IssueRow, IssueStore, NewFullReport, NewReport, ReportHoldChange,
    ReportRow, RevealDecisionWrite, RevealRequestRow, RowFilter, Sort, SortKey, SweepResult,
    VersionWrite, changed, in_trash, issue_created_data, precondition_failed,
};
use crate::actor::{Actor, Context};
use crate::error::{Error, Result};
use crate::identity::secret;
use crate::ids::{NodeId, TenantId, UserId, VersionId};
use crate::journal::memory::MemoryJournal;
use crate::journal::{ChangeInfo, EventType, NewEntry, Written};
use crate::mailing::{self, IssueRevealFields};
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
    files: BTreeMap<(TenantId, NodeId, String), NodeId>,
    /// The distinct-user sketch of each error group (`issues.error_users`).
    users: BTreeMap<(TenantId, NodeId), Vec<i64>>,
    batches: BTreeMap<(TenantId, uuid::Uuid), uuid::Uuid>,
    budgets: BTreeMap<(TenantId, NodeId), (i64, Vec<String>)>,
}

/// See the module docs.
pub struct MemoryIssueStore {
    nodes: Arc<MemoryNodeStore>,
    typed: Arc<MemoryTypedNodeStore>,
    journal: Arc<MemoryJournal>,
    admission: super::admission::Admission,
    report_sweep_lock: Arc<tokio::sync::Mutex<()>>,
    #[cfg(test)]
    admission_pool: Mutex<Option<(Arc<tokio::sync::Semaphore>, std::time::Duration)>>,
    #[cfg(test)]
    fail_error_groups: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    fail_error_groups_after: Mutex<Option<usize>>,
    #[cfg(test)]
    error_group_reads: std::sync::atomic::AtomicUsize,
    inner: Mutex<Inner>,
    /// The counts of the reveal requests (`rate_counters` on Postgres).
    counters: mailing::rate::MemoryCounters,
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
            admission: super::admission::Admission::new(2),
            report_sweep_lock: Arc::new(tokio::sync::Mutex::new(())),
            #[cfg(test)]
            admission_pool: Mutex::new(None),
            #[cfg(test)]
            fail_error_groups: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            fail_error_groups_after: Mutex::new(None),
            #[cfg(test)]
            error_group_reads: Default::default(),
            inner: Mutex::new(Inner::default()),
            counters: Default::default(),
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

    async fn lock_error_groups(&self, tenant: TenantId, app: NodeId) -> Result<Box<dyn Send>> {
        #[cfg(test)]
        let small_pool = self
            .admission_pool
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        #[cfg(test)]
        if let Some((pool, wait)) = small_pool {
            let busy = || {
                Error::api(
                    crate::ErrorCode::Unavailable,
                    "error monitoring is busy; try again",
                )
            };
            return tokio::time::timeout(wait, async {
                let local = self.admission.enter(tenant, app).await;
                let conn = pool.acquire_owned().await.map_err(|_| busy())?;
                Ok::<Box<dyn Send>, Error>(Box::new((conn, local)))
            })
            .await
            .map_err(|_| busy())?;
        }
        Ok(Box::new(self.admission.enter(tenant, app).await))
    }

    async fn monitoring_node(&self, tenant: TenantId, app: NodeId, fp: &str) -> Result<NodeId> {
        let key = (tenant, app, fp.to_owned());
        let kept = self.lock().files.get(&key).copied();
        // Not created yet, or gone: a purge by the previous release keeps the entry.
        let id = kept
            .filter(|id| self.nodes.peek(*id).is_some_and(|n| n.tenant_id == tenant))
            .unwrap_or_else(NodeId::new);
        self.lock().files.insert(key, id);
        Ok(id)
    }

    async fn monitoring_folder(&self, tenant: TenantId, app: NodeId) -> Result<Option<NodeId>> {
        let parent = self
            .nodes
            .peek(app)
            .filter(|n| {
                n.tenant_id == tenant
                    && n.trashed_at.is_none()
                    && n.node_type.as_deref() == Some(crate::apps::NODE_TYPE)
            })
            .and_then(|n| n.parent_id);
        Ok(parent.map(|p| {
            self.nodes
                .peek_child(p, "Issues")
                .filter(|n| {
                    n.tenant_id == tenant && n.kind == NodeKind::Folder && n.trashed_at.is_none()
                })
                .map_or(p, |n| n.id)
        }))
    }

    async fn error_group(
        &self,
        tenant: TenantId,
        app: NodeId,
        fp: &str,
    ) -> Result<Option<IssueRow>> {
        #[cfg(test)]
        self.error_group_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        #[cfg(test)]
        if self
            .fail_error_groups
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(Error::Internal("simulated monitoring store failure".into()));
        }
        #[cfg(test)]
        {
            let mut left = self
                .fail_error_groups_after
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(n) = left.as_mut() {
                if *n == 0 {
                    return Err(Error::Internal("simulated monitoring store failure".into()));
                }
                *n -= 1;
            }
        }
        Ok(self
            .lock()
            .rows
            .values()
            .find(|r| {
                r.tenant_id == tenant
                    && r.app_node_id == Some(app)
                    && r.source == super::IssueSource::Monitoring
                    && r.fingerprint.as_deref() == Some(fp)
            })
            .cloned())
    }

    async fn publish_children(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: uuid::Uuid,
        limit: i64,
    ) -> Result<Vec<IssueRow>> {
        Ok(self
            .lock()
            .rows
            .values()
            .filter(|r| {
                r.tenant_id == tenant
                    && r.app_node_id == Some(app)
                    && r.source == super::IssueSource::Monitoring
                    && r.deployment_id == Some(deployment)
                    && r.parent_issue_id.is_none()
                    && self
                        .issue_node(tenant, r.node_id)
                        .is_some_and(|n| n.trashed_at.is_none())
                    && !r.fingerprint.as_deref().is_some_and(|f| f.starts_with('e'))
            })
            .take(limit as usize)
            .cloned()
            .collect())
    }

    async fn browser_slot(
        &self,
        tenant: TenantId,
        app: NodeId,
        hour: i64,
        fp: &str,
    ) -> Result<bool> {
        let mut st = self.lock();
        let budget = st
            .budgets
            .entry((tenant, app))
            .or_insert_with(|| (hour, Vec::new()));
        if budget.0 < hour {
            *budget = (hour, Vec::new());
        }
        if budget.0 != hour {
            return Ok(false);
        }
        if budget.1.iter().any(|f| f == fp) {
            return Ok(true);
        }
        if budget.1.len() >= super::errors::BROWSER_CAP {
            return Ok(false);
        }
        budget.1.push(fp.to_owned());
        Ok(true)
    }

    async fn count_errors(
        &self,
        tenant: TenantId,
        node: NodeId,
        writer: uuid::Uuid,
        batch: uuid::Uuid,
        b: &super::errors::Counts,
    ) -> Result<()> {
        let mut st = self.lock();
        let key = (tenant, node);
        if st.batches.insert((tenant, writer), batch) == Some(batch) {
            return Ok(());
        }
        if !st.rows.contains_key(&key) {
            return Ok(());
        }
        let sketch = st.users.entry(key).or_default();
        let n = super::errors::merge_users(sketch, node, &b.users);
        let r = st.rows.get_mut(&key).expect("row checked under lock");
        if r.first_seen_at.is_none_or(|t| b.first < t) {
            r.first_version_id = b.version;
        }
        r.first_seen_at = Some(r.first_seen_at.map_or(b.first, |t| t.min(b.first)));
        r.last_seen_at = Some(r.last_seen_at.map_or(b.last, |t| t.max(b.last)));
        r.users = n;
        r.occurrences += b.n;
        super::errors::merge_hours(&mut r.hours, &b.hours, crate::now());
        Ok(())
    }

    async fn retire_counter_writer(&self, tenant: TenantId, writer: uuid::Uuid) -> Result<()> {
        self.lock().batches.remove(&(tenant, writer));
        Ok(())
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
                raw_hold_gen: 0,
                decision_gen: 0,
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
        // Live and new (backlog T-231), as the Postgres store.
        let live = self.issue_node(tenant, node).is_some_and(|n| {
            n.trashed_at.is_none()
                && n.created_at > crate::now() - super::reports::REPORT_ROW_DEADLINE
        });
        if !live {
            return Err(super::reports::report_row_too_late());
        }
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
                raw_hold_gen: 0,
                decision_gen: 0,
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
        if let Some(asked) = inner.reveal_requests.get(&key) {
            check_not_asked(asked, &req.fields)?;
        }
        let user_key = mailing::reveal_request_user_key(req.requested_by.0);
        let w = mailing::REVEAL_REQUEST_WINDOW_SECONDS;
        let space = mailing::REVEAL_REQUEST_TENANT_KEY;
        if self.counters.peek(ctx.tenant, &user_key, w) >= mailing::REVEAL_REQUEST_PER_USER
            || self.counters.peek(ctx.tenant, space, w) >= mailing::REVEAL_REQUEST_PER_TENANT
        {
            return Err(mailing::reveal_request_rate_limited());
        }
        self.counters.hit(ctx.tenant, &user_key, w);
        self.counters.hit(ctx.tenant, space, w);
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
        if report.decision_gen != w.expected_decision_gen {
            return Err(super::reveal::decision_changed());
        }
        if !w.allowed.is_empty() && !report.raw_copy_hold_until.is_some_and(|t| t > w.now) {
            return Err(raw_copy_gone());
        }
        report.decision_gen += 1;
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

    async fn unfinished_reports(
        &self,
        before: OffsetDateTime,
        limit: i64,
    ) -> Result<Vec<(TenantId, NodeId, NodeId)>> {
        let candidates: Vec<(TenantId, NodeId, NodeId)> = {
            let inner = self.lock();
            inner
                .rows
                .iter()
                .filter(|(k, r)| {
                    r.source == super::IssueSource::Report && !inner.reports.contains_key(k)
                })
                .filter_map(|((t, n), r)| r.app_node_id.map(|a| (*t, *n, a)))
                .collect()
        };
        let mut out: Vec<(OffsetDateTime, (TenantId, NodeId, NodeId))> = candidates
            .into_iter()
            .filter_map(|(t, n, a)| {
                let node = self.nodes.peek(n)?;
                let app_actor = crate::actor::Actor {
                    actor: crate::actor::PrincipalRef {
                        kind: crate::actor::PrincipalKind::App,
                        id: crate::ids::PrincipalId(a.0),
                    },
                    on_behalf_of: None,
                };
                // Only what a discard can remove: nobody else changed it (the node, its
                // journal), so a changed issue never blocks the page (Kimi re-check of REPORT-4).
                let touched = self
                    .journal
                    .entries(t)
                    .iter()
                    .any(|e| e.node_id == Some(n) && e.actor != app_actor);
                // A node in the trash is one whose discard stopped before its purge (it is
                // the app's own trash: `updated_by`); the discard goes on with the purge.
                (node.tenant_id == t
                    && node.created_at < before
                    && node.created_at > before - crate::retention::JOURNAL_PROOF
                    && node.created_by == app_actor
                    && node.updated_by == app_actor
                    && !touched)
                    .then_some((node.created_at, (t, n, a)))
            })
            .collect();
        out.sort_by_key(|(at, _)| *at);
        Ok(out
            .into_iter()
            .take(limit.max(0) as usize)
            .map(|(_, v)| v)
            .collect())
    }

    async fn sweep_reports(&self, now: OffsetDateTime) -> Result<SweepResult> {
        let mut inner = self.lock();
        let (mut emails_deleted, mut values_deleted) = (0u64, 0u64);
        let closed_before = now - super::reports::SHARED_VALUES_RETENTION;
        let long_closed: std::collections::BTreeSet<(TenantId, NodeId)> = inner
            .rows
            .iter()
            .filter(|(_, r)| r.status == super::IssueStatus::Closed)
            .filter(|(_, r)| r.closed_at.is_some_and(|t| t <= closed_before))
            .map(|(k, _)| *k)
            .collect();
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
            let shared = r.revealed.as_object().is_some_and(|v| !v.is_empty());
            if shared && long_closed.contains(&(*tenant, *issue)) {
                r.revealed = json!({});
                values_deleted += 1;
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
        Ok(SweepResult {
            emails_deleted,
            values_deleted,
            expired_holds,
        })
    }

    async fn report_with_issue(
        &self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Option<(Option<NodeId>, super::IssueStatus, FullReportRow)>> {
        let inner = self.lock();
        let key = (tenant, node);
        Ok(match (inner.rows.get(&key), inner.reports.get(&key)) {
            (Some(row), Some(r)) => Some((row.app_node_id, row.status, r.clone())),
            _ => None,
        })
    }

    async fn shorten_shown_hold(
        &self,
        tenant: TenantId,
        node: NodeId,
        generation: i64,
        until: OffsetDateTime,
    ) -> Result<()> {
        if let Some(r) = self.lock().reports.get_mut(&(tenant, node))
            && r.raw_hold_gen == generation
        {
            r.raw_copy_hold_until = r.raw_copy_hold_until.map(|t| t.min(until));
        }
        Ok(())
    }

    async fn clear_shown_hold(
        &self,
        tenant: TenantId,
        node: NodeId,
        generation: i64,
        email_delete_at: OffsetDateTime,
    ) -> Result<()> {
        if let Some(r) = self.lock().reports.get_mut(&(tenant, node))
            && r.raw_hold_gen == generation
        {
            r.raw_copy_hold_until = None;
            // As PostgreSQL: a reopened report whose raw copy is gone gets a date again (T-200).
            if r.reporter_email.is_some()
                && r.raw_hold_gen > 0
                && r.reporter_email_delete_at.is_none()
            {
                r.reporter_email_delete_at = Some(email_delete_at);
            }
        }
        Ok(())
    }

    async fn recent_reports(
        &self,
        since: OffsetDateTime,
        after: Option<(TenantId, NodeId)>,
        limit: i64,
    ) -> Result<Vec<(Option<NodeId>, super::IssueStatus, FullReportRow)>> {
        let inner = self.lock();
        Ok(inner
            .reports
            .iter()
            .filter(|(k, r)| r.created_at > since && after.is_none_or(|a| **k > a))
            .filter_map(|(k, r)| {
                let row = inner.rows.get(k)?;
                Some((row.app_node_id, row.status, r.clone()))
            })
            .take(limit.max(0) as usize)
            .collect())
    }

    async fn try_lock_report_sweep(&self) -> Result<Option<Box<dyn Send>>> {
        Ok(self
            .report_sweep_lock
            .clone()
            .try_lock_owned()
            .ok()
            .map(|g| Box::new(g) as Box<dyn Send>))
    }

    #[cfg(test)]
    fn configure_test_admission_pool(&self, connections: usize, wait: std::time::Duration) {
        *self
            .admission_pool
            .lock()
            .unwrap_or_else(|e| e.into_inner()) =
            Some((Arc::new(tokio::sync::Semaphore::new(connections)), wait));
    }

    #[cfg(test)]
    fn test_error_group_reads(&self) -> usize {
        self.error_group_reads
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(test)]
    fn set_test_fail_error_groups(&self, fail: bool) {
        self.fail_error_groups
            .store(fail, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    fn set_test_fail_error_groups_after(&self, after: Option<usize>) {
        *self
            .fail_error_groups_after
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = after;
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
            row.hours.clone_from(&old.hours);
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
                    r.raw_hold_gen += 1;
                    if r.reporter_email.is_some() {
                        r.reporter_email_delete_at = Some(delete_email_at);
                    }
                }
                ReportHoldChange::Reopen { hold_until } => {
                    // No hold can be restored: the deletion date stays (T-200).
                    if hold_until.is_some() {
                        r.reporter_email_delete_at = None;
                    }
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
        inner
            .files
            .retain(|(t, _, _), id| *t != tenant || *id != node);
        inner.users.remove(&(tenant, node));
        inner.rows.remove(&(tenant, node));
        Ok(())
    }

    async fn app_purged(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        let mut inner = self.lock();
        inner.budgets.remove(&(tenant, app));
        inner.files.retain(|(t, a, _), _| (*t, *a) != (tenant, app));
        for ((t, _), r) in inner.rows.iter_mut() {
            if *t == tenant && r.app_node_id == Some(app) {
                r.app_node_id = None;
            }
        }
        Ok(())
    }
}
