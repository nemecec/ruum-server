//! The in-memory [`DomainStore`] (card W-5).
//!
//! One lock over all rows; every tenant method reads and writes only the rows of its tenant.
//! Writes append `app.domain_added` and `app.domain_removed` to the memory journal when given one.

use super::*;
use crate::journal::memory::MemoryJournal;
use crate::journal::{EventType, NewEntry};
use std::collections::BTreeMap;
use std::sync::Mutex;

type Key = (TenantId, Uuid);

/// The in-memory custom domain store.
pub struct MemoryDomainStore {
    journal: Option<Arc<MemoryJournal>>,
    rows: Arc<Mutex<BTreeMap<Key, DomainRow>>>,
}

impl MemoryDomainStore {
    pub fn new(journal: Option<Arc<MemoryJournal>>) -> Self {
        let rows = Arc::new(Mutex::new(BTreeMap::<Key, DomainRow>::new()));
        if let Some(feed) = journal.as_ref().and_then(|j| j.invalidations()) {
            let rows = rows.clone();
            feed.set_domains(Box::new(move |tenant| {
                let rows = rows.lock().unwrap_or_else(|e| e.into_inner());
                rows.values()
                    .filter(|r| r.tenant_id == tenant)
                    .filter(|r| {
                        matches!(
                            r.state,
                            DomainState::Active | DomainState::PendingCertificate
                        )
                    })
                    .map(|r| (r.app_node_id, r.host.clone()))
                    .collect()
            }));
        }
        Self { journal, rows }
    }

    fn rows(&self) -> std::sync::MutexGuard<'_, BTreeMap<Key, DomainRow>> {
        self.rows.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A `pending_certificate` row's proof can take the host: checked at or after `fresh`, and no
/// newer attempt went unanswered (the T-196 rule on the pending path; Kimi review of W-5 round 2).
fn proof_usable(r: &DomainRow, fresh: OffsetDateTime) -> bool {
    r.last_checked_at
        .is_some_and(|checked| checked >= fresh && r.last_attempt_at.is_none_or(|a| a <= checked))
}

#[async_trait]
impl DomainStore for MemoryDomainStore {
    async fn list_for_app(&self, tenant: TenantId, app: NodeId) -> Result<Vec<DomainRow>> {
        let rows = self.rows();
        let mut out: Vec<DomainRow> = rows
            .values()
            .filter(|r| r.tenant_id == tenant && r.app_node_id == app)
            .cloned()
            .collect();
        out.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        Ok(out)
    }

    async fn get(&self, tenant: TenantId, app: NodeId, id: Uuid) -> Result<Option<DomainRow>> {
        let rows = self.rows();
        Ok(rows
            .get(&(tenant, id))
            .filter(|r| r.app_node_id == app)
            .cloned())
    }

    async fn insert(&self, ctx: &Context, domain: NewDomain) -> Result<InsertOutcome> {
        let mut rows = self.rows();
        // Global uniqueness of an active host across tenants (app_domains_host_idx).
        if rows
            .values()
            .any(|r| r.host == domain.host && r.state == DomainState::Active)
        {
            return Ok(InsertOutcome::ConflictActive);
        }
        // Per-tenant uniqueness of a host (app_domains_tenant_host_idx).
        if rows
            .values()
            .any(|r| r.tenant_id == ctx.tenant && r.host == domain.host)
        {
            return Ok(InsertOutcome::ConflictTenantHost);
        }
        // The per-app limit, under the same lock as the insert.
        if rows
            .values()
            .filter(|r| r.tenant_id == ctx.tenant && r.app_node_id == domain.app_node_id)
            .count()
            >= MAX_DOMAINS_PER_APP
        {
            return Ok(InsertOutcome::QuotaExceeded);
        }
        let row = DomainRow {
            tenant_id: ctx.tenant,
            id: domain.id,
            app_node_id: domain.app_node_id,
            host: domain.host.clone(),
            state: DomainState::PendingDns,
            txt_token_hash: domain.txt_token_hash,
            txt_token: Some(domain.txt_token),
            error: None,
            certificate_expires_at: None,
            pending_expires_at: Some(domain.pending_expires_at),
            last_checked_at: None,
            txt_missing_since: None,
            activated_at: None,
            last_attempt_at: None,
            created_by: ctx.actor,
            created_at: domain.created_at,
        };
        if let Some(j) = &self.journal {
            j.append(
                ctx,
                NewEntry {
                    node_id: Some(domain.app_node_id),
                    revision: None,
                    event: EventType::AppDomainAdded,
                    data: serde_json::json!({
                        "domain_id": domain.id,
                        "host": domain.host,
                    }),
                },
            )?;
        }
        rows.insert((ctx.tenant, row.id), row.clone());
        Ok(InsertOutcome::Inserted(row))
    }

    async fn remove(&self, ctx: &Context, app: NodeId, id: Uuid) -> Result<Option<DomainRow>> {
        let mut rows = self.rows();
        let Some(existing) = rows
            .get(&(ctx.tenant, id))
            .filter(|r| r.app_node_id == app)
            .cloned()
        else {
            return Ok(None);
        };
        if let Some(j) = &self.journal {
            j.append(
                ctx,
                NewEntry {
                    node_id: Some(app),
                    revision: None,
                    event: EventType::AppDomainRemoved,
                    data: serde_json::json!({
                        "domain_id": existing.id,
                        "host": existing.host,
                    }),
                },
            )?;
        }
        rows.remove(&(ctx.tenant, id));
        Ok(Some(existing))
    }

    async fn remove_app(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        let hosts: Vec<String> = {
            let mut rows = self.rows();
            let mut removed = Vec::new();
            rows.retain(|_, r| {
                if r.tenant_id == tenant && r.app_node_id == app {
                    removed.push(r.host.clone());
                    false
                } else {
                    true
                }
            });
            removed
        };
        if let Some(j) = &self.journal {
            for host in hosts {
                j.record_invalidation(
                    crate::gateway_invalidations::NewInvalidation::domain_changed(
                        tenant,
                        Some(app),
                        Some(&host),
                    ),
                );
            }
        }
        Ok(())
    }

    async fn is_active_for_app(
        &self,
        tenant: TenantId,
        app: NodeId,
        host: &str,
        now: OffsetDateTime,
    ) -> Result<bool> {
        let oldest_proof = now - time::Duration::hours(SIGN_IN_PROOF_MAX_HOURS);
        let rows = self.rows();
        Ok(rows.values().any(|r| {
            r.tenant_id == tenant
                && r.app_node_id == app
                && r.host == host
                && r.state == DomainState::Active
                && r.txt_missing_since.is_none()
                // The last attempt got an answer, and that answer is fresh enough (T-196).
                && r.last_checked_at.is_some_and(|checked| {
                    checked >= oldest_proof && r.last_attempt_at.is_none_or(|a| a <= checked)
                })
        }))
    }

    async fn tls_ask_known(&self, host: &str) -> Result<bool> {
        let now = crate::now();
        let fresh = now - time::Duration::seconds(PROOF_FRESH_SECONDS);
        let rows = self.rows();
        Ok(rows.values().any(|r| {
            r.host == host
                && matches!(
                    r.state,
                    DomainState::PendingCertificate | DomainState::Active
                )
                && r.pending_expires_at.is_none_or(|exp| exp > now)
                // A pending host gets a certificate only while activation would take it: a
                // fresh proof and no newer unanswered attempt (Kimi review of W-5 round 2).
                && (r.state != DomainState::PendingCertificate || proof_usable(r, fresh))
        }))
    }

    async fn activate_pending(
        &self,
        host: &str,
        now: OffsetDateTime,
    ) -> Result<Option<Activation>> {
        let mut rows = self.rows();
        // If another row already holds this host as active, fail any pending_certificate row for it.
        if rows
            .values()
            .any(|r| r.host == host && r.state == DomainState::Active)
        {
            return Ok(None);
        }
        let fresh = now - time::Duration::seconds(PROOF_FRESH_SECONDS);
        let target_key = rows
            .iter()
            .filter(|(_, r)| {
                r.host == host
                    && r.state == DomainState::PendingCertificate
                    && r.pending_expires_at.is_some_and(|exp| exp > now)
                    && proof_usable(r, fresh)
            })
            .max_by_key(|(_, r)| (r.last_checked_at, r.id))
            .map(|(k, _)| *k);
        let Some(key) = target_key else {
            return Ok(None);
        };
        let row = rows.get_mut(&key).expect("key exists");
        let first = row.activated_at.is_none();
        row.state = DomainState::Active;
        row.pending_expires_at = None;
        row.activated_at = row.activated_at.or(Some(now));
        row.txt_missing_since = None;
        row.error = None;
        let held = (row.tenant_id, row.app_node_id);
        // The host is now held: every other pending row of it fails (as in Postgres).
        for other in rows.values_mut() {
            if other.host == host
                && other.tenant_id != held.0
                && matches!(
                    other.state,
                    DomainState::PendingDns | DomainState::PendingCertificate
                )
            {
                other.state = DomainState::Failed;
                other.pending_expires_at = None;
                other.error = Some(DOMAIN_IN_USE_ERROR.into());
            }
        }
        drop(rows);
        if let Some(j) = &self.journal {
            j.record_invalidation(
                crate::gateway_invalidations::NewInvalidation::domain_changed(
                    held.0,
                    Some(held.1),
                    Some(host),
                ),
            );
        }
        Ok(Some(Activation {
            tenant_id: held.0,
            app_node_id: held.1,
            first,
        }))
    }

    async fn expire_pending(&self, now: OffsetDateTime, limit: u32) -> Result<u64> {
        let mut rows = self.rows();
        let keys: Vec<Key> = rows
            .iter()
            .filter(|(_, r)| {
                matches!(
                    r.state,
                    DomainState::PendingDns | DomainState::PendingCertificate
                ) && r.pending_expires_at.is_some_and(|exp| exp <= now)
            })
            .take(limit as usize)
            .map(|(k, _)| *k)
            .collect();
        let mut expired = 0u64;
        for k in keys {
            if let Some(r) = rows.get_mut(&k) {
                r.state = DomainState::Failed;
                r.pending_expires_at = None;
                r.error = Some(PENDING_EXPIRED_ERROR.into());
                expired += 1;
            }
        }
        Ok(expired)
    }

    async fn due_for_verification(
        &self,
        now: OffsetDateTime,
        pending_recheck: time::Duration,
        active_recheck: time::Duration,
        limit: u32,
    ) -> Result<Vec<DomainRow>> {
        let pending_before = now - pending_recheck;
        let active_before = now - active_recheck;
        let retry_before =
            now - active_recheck.min(time::Duration::minutes(UNANSWERED_RETRY_MINUTES));
        // The last attempt got no answer: newer than the last check (or no check at all).
        let unanswered = |r: &DomainRow| {
            r.last_attempt_at
                .is_some_and(|a| r.last_checked_at.is_none_or(|c| a > c))
        };
        // The last check or attempt, whichever is newer (`greatest` in Postgres).
        let seen = |r: &DomainRow| r.last_checked_at.max(r.last_attempt_at);
        let rows = self.rows();
        let mut due: Vec<DomainRow> = rows
            .values()
            .filter(|r| match r.state {
                DomainState::PendingDns | DomainState::PendingCertificate => {
                    r.pending_expires_at.is_none_or(|exp| exp > now)
                        && seen(r).is_none_or(|t| t <= pending_before)
                }
                DomainState::Active => {
                    seen(r).is_none_or(|t| t <= active_before)
                        || (unanswered(r) && seen(r).is_some_and(|t| t <= retry_before))
                }
                DomainState::Failed => false,
            })
            .cloned()
            .collect();
        due.sort_by(|a, b| seen(a).cmp(&seen(b)).then(a.id.cmp(&b.id)));
        due.truncate(limit as usize);
        Ok(due)
    }

    async fn record_check(&self, tenant: TenantId, id: Uuid, update: CheckUpdate) -> Result<()> {
        let mut rows = self.rows();
        if let CheckUpdate::Unreachable { now } = update {
            if let Some(row) = rows.get_mut(&(tenant, id)) {
                row.last_attempt_at = row.last_attempt_at.max(Some(now));
                // The warning only when this attempt is newer than the last answer: a late,
                // older "no answer" never hides a newer answer's status (as in Postgres).
                if row.state == DomainState::Active && row.last_checked_at.is_none_or(|c| now > c) {
                    row.error = Some(NO_ANSWER_WARNING.into());
                }
            }
            return Ok(());
        }
        if let CheckUpdate::ActiveUnanswered {
            now,
            answered_before,
            pending_expires_at,
        } = update
        {
            // No answered check for the grace period (T-196): back to `pending_dns`, unless an
            // answer arrived meanwhile (as in Postgres).
            let invalidated = if let Some(row) = rows.get_mut(&(tenant, id))
                && row.state == DomainState::Active
                && row.last_checked_at.is_none_or(|t| t <= answered_before)
            {
                row.state = DomainState::PendingDns;
                row.pending_expires_at = Some(pending_expires_at);
                row.txt_missing_since = None;
                row.last_attempt_at = row.last_attempt_at.max(Some(now));
                row.error = Some(NO_ANSWER_REVOKED_ERROR.into());
                Some((row.app_node_id, row.host.clone()))
            } else {
                None
            };
            drop(rows);
            if let Some((app, host)) = invalidated
                && let Some(j) = &self.journal
            {
                j.record_invalidation(
                    crate::gateway_invalidations::NewInvalidation::domain_changed(
                        tenant,
                        Some(app),
                        Some(&host),
                    ),
                );
            }
            return Ok(());
        }
        // An outcome older than the row's last check changes nothing (as in Postgres).
        if rows
            .get(&(tenant, id))
            .and_then(|r| r.last_checked_at)
            .is_some_and(|t| t > update.at())
        {
            return Ok(());
        }
        let conflict_active = matches!(update, CheckUpdate::PendingVerified { .. })
            && rows.get(&(tenant, id)).is_some_and(|cur| {
                rows.values().any(|other| {
                    other.host == cur.host
                        && other.state == DomainState::Active
                        && (other.tenant_id, other.id) != (tenant, id)
                })
            });
        // The newest proof decides (as in Postgres): an older proof never supersedes a newer
        // one, and a verified row moves other tenants' older `pending_certificate` rows of the
        // host back to `pending_dns`.
        let mut superseded = false;
        if let CheckUpdate::PendingVerified { now } = update
            && !conflict_active
            && let Some(host) = rows
                .get(&(tenant, id))
                .filter(|r| r.state == DomainState::PendingDns)
                .map(|r| r.host.clone())
        {
            superseded = rows.values().any(|o| {
                o.host == host
                    && o.tenant_id != tenant
                    && o.state == DomainState::PendingCertificate
                    && o.last_checked_at.is_some_and(|t| t >= now)
            });
            if !superseded {
                for other in rows.values_mut() {
                    if other.host == host
                        && other.tenant_id != tenant
                        && other.state == DomainState::PendingCertificate
                    {
                        other.state = DomainState::PendingDns;
                        other.error = Some(PROOF_SUPERSEDED_ERROR.into());
                    }
                }
            }
        }
        let Some(row) = rows.get_mut(&(tenant, id)) else {
            return Ok(());
        };
        let mut invalidated: Option<(NodeId, String)> = None;
        match update {
            CheckUpdate::PendingVerified { now } => {
                if row.state != DomainState::PendingDns {
                    return Ok(());
                }
                if superseded {
                    row.last_checked_at = Some(now);
                    row.error = Some(PROOF_SUPERSEDED_ERROR.into());
                } else if conflict_active {
                    row.state = DomainState::Failed;
                    row.pending_expires_at = None;
                    row.last_checked_at = Some(now);
                    row.error = Some(DOMAIN_IN_USE_ERROR.into());
                } else {
                    row.state = DomainState::PendingCertificate;
                    row.last_checked_at = Some(now);
                    row.error = None;
                    // As in Postgres: the next request can activate it.
                    invalidated = Some((row.app_node_id, row.host.clone()));
                }
            }
            CheckUpdate::PendingStillWaiting { now, error }
            | CheckUpdate::CertificateLost { now, error } => {
                // Records missing at `now`: back to `pending_dns` from any live state whose proof
                // is older (as in Postgres).
                if row.state == DomainState::Failed {
                    return Ok(());
                }
                row.state = DomainState::PendingDns;
                row.last_checked_at = Some(now);
                row.error = Some(error);
                row.pending_expires_at = row
                    .pending_expires_at
                    .or(Some(now + time::Duration::days(PENDING_EXPIRY_DAYS)));
                row.txt_missing_since = None;
                invalidated = Some((row.app_node_id, row.host.clone()));
            }
            CheckUpdate::CertificateStillVerified { now } => {
                if row.state != DomainState::PendingCertificate {
                    return Ok(());
                }
                row.last_checked_at = Some(now);
                row.error = None;
                invalidated = Some((row.app_node_id, row.host.clone()));
            }
            CheckUpdate::ActiveVerified { now } => {
                if row.state != DomainState::Active {
                    return Ok(());
                }
                row.last_checked_at = Some(now);
                row.txt_missing_since = None;
                row.error = None;
            }
            CheckUpdate::ActiveTxtMissing { now, first_seen } => {
                if row.state != DomainState::Active {
                    return Ok(());
                }
                row.last_checked_at = Some(now);
                row.txt_missing_since = Some(first_seen);
                row.error = Some(TXT_MISSING_WARNING.into());
            }
            CheckUpdate::ActiveRevoked {
                now,
                pending_expires_at,
            } => {
                if row.state != DomainState::Active {
                    return Ok(());
                }
                row.state = DomainState::PendingDns;
                row.pending_expires_at = Some(pending_expires_at);
                row.txt_missing_since = None;
                row.last_checked_at = Some(now);
                row.error = Some(TXT_MISSING_REVOKED_ERROR.into());
                invalidated = Some((row.app_node_id, row.host.clone()));
            }
            CheckUpdate::ActiveCnameLost {
                now,
                pending_expires_at,
            } => {
                if row.state != DomainState::Active {
                    return Ok(());
                }
                row.state = DomainState::PendingDns;
                row.pending_expires_at = Some(pending_expires_at);
                row.txt_missing_since = None;
                row.last_checked_at = Some(now);
                row.error = Some(CNAME_LOST_ERROR.into());
                invalidated = Some((row.app_node_id, row.host.clone()));
            }
            CheckUpdate::Unreachable { .. } | CheckUpdate::ActiveUnanswered { .. } => {
                unreachable!("handled above")
            }
        }
        drop(rows);
        if let Some((app, host)) = invalidated
            && let Some(j) = &self.journal
        {
            j.record_invalidation(
                crate::gateway_invalidations::NewInvalidation::domain_changed(
                    tenant,
                    Some(app),
                    Some(&host),
                ),
            );
        }
        Ok(())
    }

    async fn lookup_active(&self, host: &str) -> Result<Option<(TenantId, NodeId)>> {
        let rows = self.rows();
        Ok(rows
            .values()
            .find(|r| r.host == host && r.state == DomainState::Active)
            .map(|r| (r.tenant_id, r.app_node_id)))
    }
}
