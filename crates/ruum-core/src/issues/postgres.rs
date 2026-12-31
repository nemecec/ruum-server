//! The Postgres [`IssueStore`] (tables `issues` and `issue_reports` of migration 0011). Every
//! statement runs in a transaction with the tenant set (`ruum.tenant_id`, row-level security)
//! and filters by `tenant_id` too.

use super::reports::raw_copy_gone;
use super::reveal::{
    RevealFieldState, check_not_asked, check_reveal_request_against_report, receipt_not_found,
    reveal_decided_data, reveal_requested_data,
};
use super::store::{
    ExpiredHold, FullReportRow, IssueRow, IssueStore, KeyValue, NewFullReport, NewReport,
    ReportHoldChange, ReportRow, RevealDecisionWrite, RevealRequestRow, RowFilter, Sort, SortKey,
    SweepResult, VersionWrite, changed, in_trash, issue_created_data, precondition_failed,
};
use super::{Assignee, AssigneeKind, IssueSource, IssueStatus};
use crate::actor::{Actor, Context, PrincipalKind};
use crate::error::{Error, Result};
use crate::ids::{NodeId, TenantId, UserId, VersionId};
use crate::journal::postgres::{append, begin_tenant};
use crate::journal::{ChangeInfo, EventType, NewEntry, Written};
use crate::mailing::outbox::{Queued, queue as queue_mail, wake as wake_mail};
use crate::mailing::{self, IssueRevealFields, rate};
use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::collections::BTreeMap;
use time::OffsetDateTime;
use uuid::Uuid;

/// The `issue_reports` side of a close or reopen ([`ReportHoldChange`]), in the transaction of
/// the status write. A reopen whose raw copy is gone (`hold_until` none) keeps the reporter
/// e-mail's deletion date (backlog T-200, Kimi finding 1 on X-2); a reopen with a hold clears it.
pub(super) async fn apply_report_hold(
    tx: &mut sqlx::PgConnection,
    tenant: TenantId,
    node: NodeId,
    hold: &ReportHoldChange,
) -> Result<()> {
    match hold {
        ReportHoldChange::Close { delete_email_at } => {
            sqlx::query(
                "update issue_reports set raw_copy_hold_until = null, \
                 raw_hold_gen = raw_hold_gen + 1, reporter_email_delete_at = case when reporter_email is not null \
                 then $3 else null end \
                 where tenant_id = $1 and issue_node_id = $2",
            )
            .bind(tenant.0)
            .bind(node.0)
            .bind(*delete_email_at)
            .execute(&mut *tx)
            .await?;
        }
        ReportHoldChange::Reopen { hold_until } => {
            sqlx::query(
                "update issue_reports set raw_copy_hold_until = $3, \
                 reporter_email_delete_at = case when $3::timestamptz is null \
                 then reporter_email_delete_at else null end, raw_hold_gen = raw_hold_gen + 1 \
                 where tenant_id = $1 and issue_node_id = $2",
            )
            .bind(tenant.0)
            .bind(node.0)
            .bind(*hold_until)
            .execute(&mut *tx)
            .await?;
        }
    }
    Ok(())
}

/// The most reports whose shared values one sweep deletes; the next sweep takes the rest.
const VALUES_PER_SWEEP: i64 = 1000;

/// Deletes the values that reporters shared, 30 days after the issue closed. A reopen may come at
/// the same time: so first the reports' rows are locked (as a status change does, in that order;
/// a report that somebody changes now waits for the next sweep), then the issues' rows, whose
/// status is read again under the lock.
async fn delete_shared_values(tx: &mut sqlx::PgConnection, now: OffsetDateTime) -> Result<u64> {
    let closed_before = now - super::reports::SHARED_VALUES_RETENTION;
    let candidates: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "select r.tenant_id, r.issue_node_id from issue_reports r \
         join issues i on i.tenant_id = r.tenant_id and i.node_id = r.issue_node_id \
         where r.revealed <> '{}'::jsonb and i.status = 'closed' and i.closed_at <= $1 \
         order by r.tenant_id, r.issue_node_id limit $2 for update of r skip locked",
    )
    .bind(closed_before)
    .bind(VALUES_PER_SWEEP)
    .fetch_all(&mut *tx)
    .await?;
    if candidates.is_empty() {
        return Ok(0);
    }
    let (tenants, nodes): (Vec<Uuid>, Vec<Uuid>) = candidates.into_iter().unzip();
    let closed: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "select i.tenant_id, i.node_id from issues i \
         join unnest($1::uuid[], $2::uuid[]) k(tenant, node) \
         on i.tenant_id = k.tenant and i.node_id = k.node \
         where i.status = 'closed' and i.closed_at <= $3 for share of i",
    )
    .bind(&tenants)
    .bind(&nodes)
    .bind(closed_before)
    .fetch_all(&mut *tx)
    .await?;
    let (tenants, nodes): (Vec<Uuid>, Vec<Uuid>) = closed.into_iter().unzip();
    let done = sqlx::query(
        "update issue_reports r set revealed = '{}'::jsonb \
         from unnest($1::uuid[], $2::uuid[]) k(tenant, node) \
         where r.tenant_id = k.tenant and r.issue_node_id = k.node",
    )
    .bind(&tenants)
    .bind(&nodes)
    .execute(&mut *tx)
    .await?;
    Ok(done.rows_affected())
}

/// See the module docs.
pub struct PgIssueStore {
    pool: PgPool,
    locks: std::sync::OnceLock<PgPool>,
    /// In-process admission (one lock per app, then a share of its tenant) before a
    /// connection of the small lock pool; see [`super::admission`].
    admission: super::admission::Admission,
}

/// Lock-pool connections one tenant may hold at once on one replica.
const TENANT_ADMISSIONS: usize = 2;

/// Connections of the advisory lock pool: at most this many apps admit new error groups at
/// once on one replica.
const ADMISSION_CONNECTIONS: u32 = 8;
/// The longest wait for an app's admission lock; the ingest then fails and is retried.
const ADMISSION_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

impl PgIssueStore {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            locks: Default::default(),
            admission: super::admission::Admission::new(TENANT_ADMISSIONS),
        }
    }
}

const COLS: &str = "i.tenant_id, i.node_id, i.status, i.source, i.template_id, \
    i.template_version, i.app_node_id, i.fingerprint, i.parent_issue_id, i.deployment_id, \
    i.assignee_kind, i.assignee_id, i.occurrences, i.error_hours, i.users, i.first_seen_at, i.last_seen_at, \
    i.first_version_id, i.muted_until, i.closed_at, i.updated_at";

fn row_of(r: &sqlx::postgres::PgRow) -> Result<IssueRow> {
    let kind: Option<PrincipalKind> = r.try_get("assignee_kind")?;
    let id: Option<Uuid> = r.try_get("assignee_id")?;
    let assignee = match (kind, id) {
        (Some(PrincipalKind::User), Some(id)) => Some(Assignee {
            kind: AssigneeKind::User,
            id,
        }),
        (Some(PrincipalKind::Agent), Some(id)) => Some(Assignee {
            kind: AssigneeKind::Agent,
            id,
        }),
        _ => None,
    };
    Ok(IssueRow {
        tenant_id: TenantId(r.try_get("tenant_id")?),
        node_id: NodeId(r.try_get("node_id")?),
        status: r.try_get::<IssueStatus, _>("status")?,
        source: r.try_get::<IssueSource, _>("source")?,
        template_id: r.try_get("template_id")?,
        template_version: r.try_get("template_version")?,
        app_node_id: r.try_get::<Option<Uuid>, _>("app_node_id")?.map(NodeId),
        fingerprint: r.try_get("fingerprint")?,
        parent_issue_id: r.try_get("parent_issue_id")?,
        deployment_id: r.try_get("deployment_id")?,
        assignee,
        occurrences: r.try_get("occurrences")?,
        hours: r
            .try_get::<sqlx::types::Json<super::errors::HourlyCounts>, _>("error_hours")?
            .0,
        users: r.try_get("users")?,
        first_seen_at: r.try_get("first_seen_at")?,
        last_seen_at: r.try_get("last_seen_at")?,
        first_version_id: r.try_get("first_version_id")?,
        muted_until: r.try_get("muted_until")?,
        closed_at: r.try_get("closed_at")?,
        updated_at: r.try_get("updated_at")?,
    })
}

/// Inserts `row` (nothing on a conflict); true when it inserted.
async fn insert(conn: &mut sqlx::PgConnection, row: &IssueRow) -> Result<bool> {
    let done = sqlx::query(
        "insert into issues (tenant_id, node_id, status, source, template_id, template_version, \
         app_node_id, fingerprint, parent_issue_id, deployment_id, assignee_kind, assignee_id, \
         muted_until, closed_at, updated_at) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15) \
         on conflict (tenant_id, node_id) do nothing",
    )
    .bind(row.tenant_id.0)
    .bind(row.node_id.0)
    .bind(row.status)
    .bind(row.source)
    .bind(&row.template_id)
    .bind(&row.template_version)
    .bind(row.app_node_id.map(|n| n.0))
    .bind(&row.fingerprint)
    .bind(row.parent_issue_id)
    .bind(row.deployment_id)
    .bind(row.assignee.map(|a| a.kind.principal_kind()))
    .bind(row.assignee.map(|a| a.id))
    .bind(row.muted_until)
    .bind(row.closed_at)
    .bind(row.updated_at)
    .execute(&mut *conn)
    .await?;
    Ok(done.rows_affected() == 1)
}

const FULL_REPORT_COLS: &str = "tenant_id, issue_node_id, visit_id, reporter, reporter_member, \
    reporter_email, reporter_email_delete_at, choices, context, report_title, screenshot_node_id, \
    records, raw_records, raw_copy_hold_until, receipt_token_hash, receipt_expires_at, revealed, \
    refused_fields, created_at, raw_hold_gen, decision_gen";

fn full_report_of(r: &sqlx::postgres::PgRow) -> Result<FullReportRow> {
    let hash_bytes: Option<Vec<u8>> = r.try_get("receipt_token_hash")?;
    let receipt_token_hash = match hash_bytes {
        Some(b) if b.len() == 32 => {
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&b);
            Some(arr)
        }
        Some(_) => {
            return Err(Error::Internal(
                "issue_reports.receipt_token_hash is not 32 bytes".into(),
            ));
        }
        None => None,
    };
    Ok(FullReportRow {
        tenant_id: TenantId(r.try_get("tenant_id")?),
        issue_node_id: NodeId(r.try_get("issue_node_id")?),
        visit_id: r.try_get("visit_id")?,
        reporter: r.try_get("reporter")?,
        reporter_member: r.try_get("reporter_member")?,
        reporter_email: r.try_get("reporter_email")?,
        reporter_email_delete_at: r.try_get("reporter_email_delete_at")?,
        choices: r.try_get("choices")?,
        context: r.try_get("context")?,
        report_title: r.try_get("report_title")?,
        screenshot_node_id: r.try_get("screenshot_node_id")?,
        records: r.try_get("records")?,
        raw_records: r.try_get("raw_records")?,
        raw_copy_hold_until: r.try_get("raw_copy_hold_until")?,
        receipt_token_hash,
        receipt_expires_at: r.try_get("receipt_expires_at")?,
        revealed: r.try_get("revealed")?,
        refused_fields: r.try_get("refused_fields")?,
        created_at: r.try_get("created_at")?,
        raw_hold_gen: r.try_get("raw_hold_gen")?,
        decision_gen: r.try_get("decision_gen")?,
    })
}

fn reveal_request_of(r: &sqlx::postgres::PgRow) -> Result<RevealRequestRow> {
    let fields_val: Value = r.try_get("fields")?;
    let fields: BTreeMap<String, RevealFieldState> = serde_json::from_value(fields_val)
        .map_err(|e| Error::Internal(format!("issue_reveal_requests.fields: {e}")))?;
    Ok(RevealRequestRow {
        tenant_id: TenantId(r.try_get("tenant_id")?),
        id: r.try_get("id")?,
        issue_node_id: NodeId(r.try_get("issue_node_id")?),
        fields,
        reason: r.try_get("reason")?,
        requested_by: UserId(r.try_get("requested_by")?),
        created_at: r.try_get("created_at")?,
        decided_at: r.try_get("decided_at")?,
    })
}

fn time_of(nanos: i128) -> Result<OffsetDateTime> {
    OffsetDateTime::from_unix_timestamp_nanos(nanos)
        .map_err(|_| Error::api(crate::error::ErrorCode::BadRequest, "bad cursor time"))
}

#[async_trait]
impl IssueStore for PgIssueStore {
    async fn insert_created(&self, ctx: &Context, row: &IssueRow) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        // The node must be live, and stays so until the commit (`for share` waits for a trash
        // or a purge that runs, and makes them wait): a create sent again never races a purge.
        let live: Option<Uuid> = sqlx::query_scalar(
            "select id from nodes where tenant_id = $1 and id = $2 and kind = 'typed' \
             and type = $3 and trashed_at is null for share",
        )
        .bind(ctx.tenant.0)
        .bind(row.node_id.0)
        .bind(super::NODE_TYPE)
        .fetch_optional(&mut *tx)
        .await?;
        if live.is_none() {
            tx.commit().await?;
            return Ok(false);
        }
        let inserted = insert(&mut tx, row).await?;
        if inserted {
            append(
                &mut tx,
                ctx,
                NewEntry {
                    node_id: Some(row.node_id),
                    revision: None,
                    event: EventType::IssueCreated,
                    data: issue_created_data(row),
                },
            )
            .await?;
        }
        tx.commit().await?;
        Ok(inserted)
    }

    async fn insert_row(&self, row: &IssueRow) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, row.tenant_id).await?;
        let inserted = insert(&mut tx, row).await?;
        tx.commit().await?;
        Ok(inserted)
    }

    async fn lock_error_groups(&self, tenant: TenantId, app: NodeId) -> Result<Box<dyn Send>> {
        let busy = || {
            Error::api(
                crate::ErrorCode::Unavailable,
                "error monitoring is busy; try again",
            )
        };
        tokio::time::timeout(ADMISSION_WAIT, async {
            let local = self.admission.enter(tenant, app).await;
            // A holder must still be able to acquire a connection for the issue write.
            let pool = self.locks.get_or_init(|| {
                sqlx::postgres::PgPoolOptions::new()
                    .max_connections(ADMISSION_CONNECTIONS)
                    .min_connections(0)
                    .idle_timeout(std::time::Duration::from_secs(60))
                    .connect_lazy_with(crate::db_pool::holder_options(&self.pool))
            });
            let mut tx = pool.begin().await?;
            sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
                .bind(format!("monitoring/{tenant}/{app}"))
                .execute(&mut *tx)
                .await?;
            // Tuple fields drop in order: the transaction (advisory lock) before the local
            // admission, so the next local batch does not wait on a lock still held.
            Ok::<Box<dyn Send>, Error>(Box::new((tx, local)))
        })
        .await
        .map_err(|_| busy())?
    }

    async fn monitoring_node(&self, tenant: TenantId, app: NodeId, fp: &str) -> Result<NodeId> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // The kept ID is replaced when its node is gone: a purge by the previous release
        // does not delete this row (review of O-3a, Kimi finding 3).
        let id: Uuid = sqlx::query_scalar("insert into issue_monitoring_files
            (tenant_id,app_node_id,fingerprint,node_id) values ($1,$2,$3,$4)
            on conflict (tenant_id,app_node_id,fingerprint) do update set node_id =
              case when exists (select 1 from nodes n where n.tenant_id = issue_monitoring_files.tenant_id
                  and n.id = issue_monitoring_files.node_id)
                then issue_monitoring_files.node_id else excluded.node_id end
            returning node_id").bind(tenant.0).bind(app.0).bind(fp).bind(NodeId::new().0)
            .fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok(NodeId(id))
    }

    async fn monitoring_folder(&self, tenant: TenantId, app: NodeId) -> Result<Option<NodeId>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let id: Option<Uuid> = sqlx::query_scalar(
            "select coalesce((select f.id from nodes f where f.tenant_id = a.tenant_id
                 and f.parent_id = a.parent_id and f.kind = 'folder' and lower(f.name) = 'issues'
                 and f.trashed_at is null limit 1), a.parent_id)
             from nodes a where a.tenant_id = $1 and a.id = $2 and a.type = $3 and a.trashed_at is null"
        ).bind(tenant.0).bind(app.0).bind(crate::apps::NODE_TYPE).fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        Ok(id.map(NodeId))
    }

    async fn error_group(
        &self,
        tenant: TenantId,
        app: NodeId,
        fp: &str,
    ) -> Result<Option<IssueRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {COLS} from issues i where i.tenant_id = $1
             and i.app_node_id = $2 and i.source = 'monitoring' and i.fingerprint = $3"
        )))
        .bind(tenant.0)
        .bind(app.0)
        .bind(fp)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        row.as_ref().map(row_of).transpose()
    }

    async fn publish_children(
        &self,
        tenant: TenantId,
        app: NodeId,
        deployment: Uuid,
        limit: i64,
    ) -> Result<Vec<IssueRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {COLS} from issues i where i.tenant_id = $1
             and i.app_node_id = $2 and i.source = 'monitoring' and i.deployment_id = $3
             and i.parent_issue_id is null and i.fingerprint not like 'e%'
             and exists (select 1 from nodes n where n.tenant_id=i.tenant_id and n.id=i.node_id and n.trashed_at is null)
             limit $4"
        )))
        .bind(tenant.0)
        .bind(app.0)
        .bind(deployment)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(row_of).collect()
    }

    async fn browser_slot(
        &self,
        tenant: TenantId,
        app: NodeId,
        hour: i64,
        fp: &str,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row = sqlx::query(
            "select hour, fingerprints from issue_browser_budget
            where tenant_id=$1 and app_node_id=$2",
        )
        .bind(tenant.0)
        .bind(app.0)
        .fetch_optional(&mut *tx)
        .await?;
        let mut slots: Vec<String> = Vec::new();
        if let Some(row) = row {
            let previous: i64 = row.try_get("hour")?;
            if previous > hour {
                return Ok(false);
            }
            if previous == hour {
                slots = row.try_get("fingerprints")?;
                if slots.iter().any(|f| f == fp) {
                    return Ok(true);
                }
                if slots.len() >= super::errors::BROWSER_CAP {
                    return Ok(false);
                }
            }
        }
        slots.push(fp.to_owned());
        sqlx::query(
            "insert into issue_browser_budget (tenant_id,app_node_id,hour,fingerprints)
            values ($1,$2,$3,$4) on conflict (tenant_id,app_node_id) do update
            set hour=excluded.hour, fingerprints=excluded.fingerprints",
        )
        .bind(tenant.0)
        .bind(app.0)
        .bind(hour)
        .bind(slots)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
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
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let fresh = sqlx::query(
            "insert into issue_counter_workers (tenant_id,writer,last_batch)
             values ($1,$2,$3) on conflict (tenant_id,writer) do update
             set last_batch=excluded.last_batch, updated_at=now()
             where issue_counter_workers.last_batch <> excluded.last_batch",
        )
        .bind(tenant.0)
        .bind(writer)
        .bind(batch)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if fresh == 0 {
            return Ok(());
        }
        // Rows of workers that stopped without deleting theirs (a crash); a live worker
        // touches its row on every flush. Few rows per tenant (one per live worker).
        sqlx::query(
            "delete from issue_counter_workers where tenant_id=$1 and writer<>$2
             and updated_at < now() - interval '1 day'",
        )
        .bind(tenant.0)
        .bind(writer)
        .execute(&mut *tx)
        .await?;
        let previous = sqlx::query(
            "select error_hours, error_users from issues where tenant_id=$1 and node_id=$2 for update",
        )
        .bind(tenant.0)
        .bind(node.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(previous) = previous else {
            tx.commit().await?;
            return Ok(());
        };
        let mut hours = previous
            .try_get::<sqlx::types::Json<super::errors::HourlyCounts>, _>("error_hours")?
            .0;
        let mut sketch: Vec<i64> = previous.try_get("error_users")?;
        super::errors::merge_hours(&mut hours, &b.hours, crate::now());
        let users = super::errors::merge_users(&mut sketch, node, &b.users);
        sqlx::query("update issues set error_hours=$3, error_users=$4, users=$5, occurrences=occurrences+$6,
              first_version_id=case when first_seen_at is null or first_seen_at > $7 then $9 else first_version_id end,
              first_seen_at=least(first_seen_at,$7), last_seen_at=greatest(last_seen_at,$8)
            where tenant_id=$1 and node_id=$2")
            .bind(tenant.0).bind(node.0).bind(sqlx::types::Json(hours)).bind(sketch).bind(users)
            .bind(b.n).bind(b.first).bind(b.last).bind(b.version).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn retire_counter_writer(&self, tenant: TenantId, writer: Uuid) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query("delete from issue_counter_workers where tenant_id=$1 and writer=$2")
            .bind(tenant.0)
            .bind(writer)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn get(&self, tenant: TenantId, node: NodeId) -> Result<Option<IssueRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let sql = format!("select {COLS} from issues i where i.tenant_id = $1 and i.node_id = $2");
        let r = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(tenant.0)
            .bind(node.0)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        r.as_ref().map(row_of).transpose()
    }

    async fn is_live(&self, tenant: TenantId, node: NodeId) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let live: bool = sqlx::query_scalar(
            "select exists (select 1 from nodes where tenant_id = $1 and id = $2 \
             and kind = 'typed' and type = $3 and trashed_at is null)",
        )
        .bind(tenant.0)
        .bind(node.0)
        .bind(super::NODE_TYPE)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(live)
    }

    async fn content(&self, tenant: TenantId, node: NodeId) -> Result<Option<(Value, VersionId)>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let r = sqlx::query(
            "select v.id, v.manifest from nodes n \
             join versions v on v.tenant_id = n.tenant_id and v.id = n.head_version \
             where n.tenant_id = $1 and n.id = $2 and n.kind = 'typed' and n.type = $3",
        )
        .bind(tenant.0)
        .bind(node.0)
        .bind(super::NODE_TYPE)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some(r) = r else { return Ok(None) };
        let id: Uuid = r.try_get("id")?;
        let bytes: Option<Vec<u8>> = r.try_get("manifest")?;
        let Some(bytes) = bytes else { return Ok(None) };
        let v: Value = serde_json::from_slice(&bytes)
            .map_err(|e| Error::Internal(format!("issue manifest: {e}")))?;
        Ok(Some((v, VersionId(id))))
    }

    async fn app_owner(&self, tenant: TenantId, app: NodeId) -> Result<Option<UserId>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let owner: Option<Uuid> = sqlx::query_scalar(
            "select owner_id from nodes where tenant_id = $1 and id = $2 and kind = 'typed' \
             and type = $3 and trashed_at is null",
        )
        .bind(tenant.0)
        .bind(app.0)
        .bind(crate::apps::NODE_TYPE)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(owner.map(UserId))
    }

    async fn app_exists(&self, tenant: TenantId, app: NodeId) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let found: bool = sqlx::query_scalar(
            "select exists (select 1 from apps where tenant_id = $1 and node_id = $2)",
        )
        .bind(tenant.0)
        .bind(app.0)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(found)
    }

    async fn report(&self, tenant: TenantId, node: NodeId) -> Result<Option<ReportRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let r = sqlx::query(
            "select reporter, reporter_member, reporter_email is not null as email_given, \
             choices, context, screenshot_node_id, records, raw_copy_hold_until, revealed \
             from issue_reports where tenant_id = $1 and issue_node_id = $2",
        )
        .bind(tenant.0)
        .bind(node.0)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some(r) = r else { return Ok(None) };
        Ok(Some(ReportRow {
            reporter: r.try_get("reporter")?,
            reporter_member: r.try_get("reporter_member")?,
            email_given: r.try_get("email_given")?,
            choices: r.try_get("choices")?,
            context: r.try_get("context")?,
            screenshot_node_id: r.try_get("screenshot_node_id")?,
            records: r.try_get("records")?,
            raw_copy_hold_until: r.try_get("raw_copy_hold_until")?,
            revealed: r.try_get("revealed")?,
        }))
    }

    async fn insert_report(&self, tenant: TenantId, node: NodeId, r: NewReport) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "insert into issue_reports (tenant_id, issue_node_id, visit_id, reporter, \
             reporter_member, choices, context, records) values ($1, $2, $3, $4, $5, $6, $7, $8) \
             on conflict (tenant_id, issue_node_id) do update set \
             visit_id = excluded.visit_id, reporter = excluded.reporter, \
             reporter_member = excluded.reporter_member, reporter_email = null, \
             reporter_email_delete_at = null, choices = excluded.choices, \
             context = excluded.context, report_title = '', screenshot_node_id = null, \
             records = excluded.records, raw_copy_hold_until = null, receipt_token_hash = null, \
             receipt_expires_at = null, revealed = '{}'::jsonb, refused_fields = '{}'",
        )
        .bind(tenant.0)
        .bind(node.0)
        .bind(&r.visit_id)
        .bind(&r.reporter)
        .bind(r.reporter_member)
        .bind(&r.choices)
        .bind(&r.context)
        .bind(r.records)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn insert_full_report(
        &self,
        tenant: TenantId,
        node: NodeId,
        r: NewFullReport,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // The issue must be live and new (backlog T-231): locked for share, so the report sweep's
        // removal (which locks the node for update) waits for this row. The age is read by the
        // clock (not the transaction's start), and Postgres ends a statement of this transaction
        // that runs, or an idle time between them that lasts, longer than REPORT_ROW_TX_LIMIT:
        // so a row commits a few such limits after REPORT_ROW_DEADLINE from the issue's creation
        // at the latest, or not at all, and the sweep, which takes only issues older than
        // UNFINISHED_REPORT_AGE, never removes an issue whose row is about to commit (Kimi
        // re-check 2 of REPORT-4).
        for limit in ["statement_timeout", "idle_in_transaction_session_timeout"] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "set local {limit} = '{}s'",
                super::reports::REPORT_ROW_TX_LIMIT.whole_seconds()
            )))
            .execute(&mut *tx)
            .await?;
        }
        let live: Option<i32> = sqlx::query_scalar(
            "select 1 from nodes where tenant_id = $1 and id = $2 and trashed_at is null \
             and created_at > clock_timestamp() - make_interval(secs => $3) for share",
        )
        .bind(tenant.0)
        .bind(node.0)
        .bind(super::reports::REPORT_ROW_DEADLINE.whole_seconds() as f64)
        .fetch_optional(&mut *tx)
        .await?;
        if live.is_none() {
            return Err(super::reports::report_row_too_late());
        }
        sqlx::query(
            "insert into issue_reports (tenant_id, issue_node_id, visit_id, reporter, \
             reporter_member, reporter_email, reporter_email_delete_at, choices, context, \
             report_title, screenshot_node_id, records, raw_copy_hold_until, receipt_token_hash, \
             receipt_expires_at, revealed, refused_fields, created_at, raw_records) \
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, \
             $17, $18, $19)",
        )
        .bind(tenant.0)
        .bind(node.0)
        .bind(&r.visit_id)
        .bind(&r.reporter)
        .bind(r.reporter_member)
        .bind(&r.reporter_email)
        .bind(r.reporter_email_delete_at)
        .bind(&r.choices)
        .bind(&r.context)
        .bind(&r.report_title)
        .bind(r.screenshot_node_id)
        .bind(r.records)
        .bind(r.raw_copy_hold_until)
        .bind(r.receipt_token_hash.as_ref().map(|h| h.as_slice()))
        .bind(r.receipt_expires_at)
        .bind(&r.revealed)
        .bind(&r.refused_fields)
        .bind(r.created_at)
        .bind(&r.raw_records)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn report_full(&self, tenant: TenantId, node: NodeId) -> Result<Option<FullReportRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let sql = format!(
            "select {FULL_REPORT_COLS} from issue_reports \
             where tenant_id = $1 and issue_node_id = $2"
        );
        let r = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(tenant.0)
            .bind(node.0)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        r.as_ref().map(full_report_of).transpose()
    }

    async fn lookup_receipt(
        &self,
        token_hash: &[u8; 32],
        _now: OffsetDateTime,
    ) -> Result<Option<(TenantId, NodeId)>> {
        let r = sqlx::query("select tenant_id, issue_node_id from ruum_issue_receipt_lookup($1)")
            .bind(&token_hash[..])
            .fetch_optional(&self.pool)
            .await?;
        let Some(r) = r else { return Ok(None) };
        let tenant: Uuid = r.try_get("tenant_id")?;
        let issue: Uuid = r.try_get("issue_node_id")?;
        Ok(Some((TenantId(tenant), NodeId(issue))))
    }

    async fn list_reveal_requests(
        &self,
        tenant: TenantId,
        issue: NodeId,
    ) -> Result<Vec<RevealRequestRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(
            "select tenant_id, id, issue_node_id, fields, reason, requested_by, created_at, \
             decided_at from issue_reveal_requests \
             where tenant_id = $1 and issue_node_id = $2 \
             order by created_at asc, id asc",
        )
        .bind(tenant.0)
        .bind(issue.0)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter().map(reveal_request_of).collect()
    }

    async fn create_reveal_request(
        &self,
        ctx: &Context,
        req: &RevealRequestRow,
        mail: Option<(String, IssueRevealFields)>,
    ) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        let sql = format!(
            "select {FULL_REPORT_COLS} from issue_reports \
             where tenant_id = $1 and issue_node_id = $2 for update"
        );
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(ctx.tenant.0)
            .bind(req.issue_node_id.0)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(super::reveal::not_a_report)?;
        let report = full_report_of(&row)?;
        let field_names: Vec<String> = req.fields.keys().cloned().collect();
        check_reveal_request_against_report(&report, &field_names, req.created_at)?;
        // The lock of the report orders the requests of the issue.
        let open = sqlx::query(
            "select tenant_id, id, issue_node_id, fields, reason, requested_by, created_at, \
             decided_at from issue_reveal_requests \
             where tenant_id = $1 and issue_node_id = $2 and decided_at is null",
        )
        .bind(ctx.tenant.0)
        .bind(req.issue_node_id.0)
        .fetch_all(&mut *tx)
        .await?;
        let open = open
            .iter()
            .map(reveal_request_of)
            .collect::<Result<Vec<_>>>()?;
        check_not_asked(&open, &req.fields)?;
        // A refused request counts nothing: the transaction ends with the error.
        let user_key = mailing::reveal_request_user_key(req.requested_by.0);
        let w = mailing::REVEAL_REQUEST_WINDOW_SECONDS;
        if rate::hit(&mut tx, ctx.tenant, &user_key, w).await? > mailing::REVEAL_REQUEST_PER_USER
            || rate::hit(&mut tx, ctx.tenant, mailing::REVEAL_REQUEST_TENANT_KEY, w).await?
                > mailing::REVEAL_REQUEST_PER_TENANT
        {
            return Err(mailing::reveal_request_rate_limited());
        }

        let fields_json = serde_json::to_value(&req.fields)
            .map_err(|e| Error::Internal(format!("reveal request fields: {e}")))?;
        sqlx::query(
            "insert into issue_reveal_requests (tenant_id, id, issue_node_id, fields, reason, \
             requested_by, created_at, decided_at) \
             values ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(ctx.tenant.0)
        .bind(req.id)
        .bind(req.issue_node_id.0)
        .bind(&fields_json)
        .bind(&req.reason)
        .bind(req.requested_by.0)
        .bind(req.created_at)
        .bind(req.decided_at)
        .execute(&mut *tx)
        .await?;

        append(
            &mut tx,
            ctx,
            NewEntry {
                node_id: Some(req.issue_node_id),
                revision: None,
                event: EventType::IssueRevealRequested,
                data: reveal_requested_data(req.id, &field_names),
            },
        )
        .await?;

        let has_mail = mail.is_some();
        if let Some((to_email, mail_fields)) = mail {
            queue_mail(
                &mut tx,
                ctx.tenant,
                &to_email,
                Some(req.requested_by.0),
                &Queued::IssueReveal {
                    issue_node_id: req.issue_node_id.0,
                    fields: mail_fields,
                },
            )
            .await?;
        }

        tx.commit().await?;
        if has_mail {
            wake_mail();
        }
        Ok(true)
    }

    async fn apply_reveal_decision(&self, w: RevealDecisionWrite) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, w.tenant).await?;
        let sql = format!(
            "select {FULL_REPORT_COLS} from issue_reports \
             where tenant_id = $1 and issue_node_id = $2 for update"
        );
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(w.tenant.0)
            .bind(w.issue_node_id.0)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(receipt_not_found)?;
        let mut report = full_report_of(&row)?;
        if report.decision_gen != w.expected_decision_gen {
            return Err(super::reveal::decision_changed());
        }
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

        sqlx::query(
            "update issue_reports set choices = $3, revealed = $4, refused_fields = $5, \
             decision_gen = decision_gen + 1 where tenant_id = $1 and issue_node_id = $2",
        )
        .bind(w.tenant.0)
        .bind(w.issue_node_id.0)
        .bind(&report.choices)
        .bind(&report.revealed)
        .bind(&report.refused_fields)
        .execute(&mut *tx)
        .await?;

        let req_rows = sqlx::query(
            "select tenant_id, id, issue_node_id, fields, reason, requested_by, created_at, \
             decided_at from issue_reveal_requests \
             where tenant_id = $1 and issue_node_id = $2 for update",
        )
        .bind(w.tenant.0)
        .bind(w.issue_node_id.0)
        .fetch_all(&mut *tx)
        .await?;
        for r_row in &req_rows {
            let mut r = reveal_request_of(r_row)?;
            let targeted = w.request_id == Some(r.id);
            if !targeted && r.decided_at.is_some() {
                continue;
            }
            let mut changed = false;
            for f in &w.allowed {
                if let Some(st) = r.fields.get_mut(f)
                    && *st != RevealFieldState::Allowed
                {
                    *st = RevealFieldState::Allowed;
                    changed = true;
                }
            }
            for f in &w.refused {
                if let Some(st) = r.fields.get_mut(f)
                    && *st != RevealFieldState::Refused
                {
                    *st = RevealFieldState::Refused;
                    changed = true;
                }
            }
            if r.decided_at.is_none()
                && r.fields.values().all(|st| *st != RevealFieldState::Pending)
            {
                r.decided_at = Some(w.now);
                changed = true;
            }
            if changed {
                let fields_json = serde_json::to_value(&r.fields)
                    .map_err(|e| Error::Internal(format!("reveal request fields: {e}")))?;
                sqlx::query(
                    "update issue_reveal_requests set fields = $3, decided_at = $4 \
                     where tenant_id = $1 and id = $2",
                )
                .bind(w.tenant.0)
                .bind(r.id)
                .bind(&fields_json)
                .bind(r.decided_at)
                .execute(&mut *tx)
                .await?;
            }
        }

        let actor_ctx = Context {
            tenant: w.tenant,
            actor: Actor::issue_receipt(w.issue_node_id),
            scope: None,
            idempotency_key: None,
        };
        append(
            &mut tx,
            &actor_ctx,
            NewEntry {
                node_id: Some(w.issue_node_id),
                revision: None,
                event: EventType::IssueRevealDecided,
                data: reveal_decided_data(w.request_id, &w.allowed, &w.refused),
            },
        )
        .await?;

        tx.commit().await?;
        Ok(())
    }

    async fn unfinished_reports(
        &self,
        before: OffsetDateTime,
        limit: i64,
    ) -> Result<Vec<(TenantId, NodeId, NodeId)>> {
        // Every tenant: a system read, as the other sweeps.
        let mut tx = self.pool.begin().await?;
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await?;
        let rows = sqlx::query(
            "select i.tenant_id, i.node_id, i.app_node_id from issues i \
             join nodes n on n.tenant_id = i.tenant_id and n.id = i.node_id \
             where i.source = 'report' and i.app_node_id is not null \
             and (n.trashed_at is null or n.trash_root = n.id) and n.created_at < $1 \
             and n.created_at > $3 \
             and n.created_kind = 'app' and n.created_by = i.app_node_id \
             and n.updated_kind = 'app' and n.updated_by = i.app_node_id \
             and not exists (select 1 from issue_reports r \
                 where r.tenant_id = i.tenant_id and r.issue_node_id = i.node_id) \
             and not exists (select 1 from journal j \
                 where j.tenant_id = i.tenant_id and j.node_id = i.node_id \
                 and (j.actor_kind <> 'app' or j.actor <> i.app_node_id \
                      or j.on_behalf_of is not null)) \
             order by n.created_at limit $2",
        )
        .bind(before)
        .bind(limit)
        // Older: the journal no longer proves that nobody touched the issue (card ERASE-1).
        .bind(before - crate::retention::JOURNAL_PROOF)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter()
            .map(|r| {
                Ok((
                    TenantId(r.try_get("tenant_id")?),
                    NodeId(r.try_get("node_id")?),
                    NodeId(r.try_get("app_node_id")?),
                ))
            })
            .collect()
    }

    async fn sweep_reports(&self, now: OffsetDateTime) -> Result<SweepResult> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await?;
        let emails_deleted = sqlx::query(
            "update issue_reports set reporter_email = null, reporter_email_delete_at = null \
             where reporter_email is not null and reporter_email_delete_at is not null \
             and reporter_email_delete_at <= $1",
        )
        .bind(now)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let values_deleted = delete_shared_values(&mut tx, now).await?;
        let rows = sqlx::query(
            "update issue_reports r set raw_copy_hold_until = null \
             from issues i \
             where i.tenant_id = r.tenant_id and i.node_id = r.issue_node_id \
             and r.raw_copy_hold_until is not null and r.raw_copy_hold_until <= $1 \
             returning r.tenant_id, i.app_node_id, r.issue_node_id, r.visit_id",
        )
        .bind(now)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut expired_holds = Vec::with_capacity(rows.len());
        for r in rows {
            expired_holds.push(ExpiredHold {
                tenant_id: TenantId(r.try_get("tenant_id")?),
                app_node_id: r.try_get::<Option<Uuid>, _>("app_node_id")?.map(NodeId),
                issue_node_id: NodeId(r.try_get("issue_node_id")?),
                visit_id: r.try_get("visit_id")?,
            });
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
    ) -> Result<Option<(Option<NodeId>, IssueStatus, FullReportRow)>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let cols = FULL_REPORT_COLS
            .split(", ")
            .map(|c| format!("r.{}", c.trim()))
            .collect::<Vec<_>>()
            .join(", ");
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {cols}, i.app_node_id, i.status::text as issue_status from issue_reports r \
             join issues i on i.tenant_id = r.tenant_id and i.node_id = r.issue_node_id \
             where r.tenant_id = $1 and r.issue_node_id = $2"
        )))
        .bind(tenant.0)
        .bind(node.0)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some(r) = row else {
            return Ok(None);
        };
        let app: Option<Uuid> = r.try_get("app_node_id")?;
        let status: String = r.try_get("issue_status")?;
        let status = IssueStatus::parse(&status)
            .ok_or_else(|| Error::Internal(format!("issue status {status}")))?;
        Ok(Some((app.map(NodeId), status, full_report_of(&r)?)))
    }

    async fn shorten_shown_hold(
        &self,
        tenant: TenantId,
        node: NodeId,
        generation: i64,
        until: OffsetDateTime,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "update issue_reports set raw_copy_hold_until = $4 \
             where tenant_id = $1 and issue_node_id = $2 and raw_hold_gen = $3 \
             and raw_copy_hold_until > $4",
        )
        .bind(tenant.0)
        .bind(node.0)
        .bind(generation)
        .bind(until)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn clear_shown_hold(
        &self,
        tenant: TenantId,
        node: NodeId,
        generation: i64,
        email_delete_at: OffsetDateTime,
    ) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // A reopened report (generation above 0) whose raw copy turned out gone after the
        // reopen cleared the e-mail's deletion date gets a date again (T-200).
        sqlx::query(
            "update issue_reports set raw_copy_hold_until = null, \
             reporter_email_delete_at = case when reporter_email is not null and raw_hold_gen > 0 \
             then coalesce(reporter_email_delete_at, $4) else reporter_email_delete_at end \
             where tenant_id = $1 and issue_node_id = $2 and raw_hold_gen = $3",
        )
        .bind(tenant.0)
        .bind(node.0)
        .bind(generation)
        .bind(email_delete_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn recent_reports(
        &self,
        since: OffsetDateTime,
        after: Option<(TenantId, NodeId)>,
        limit: i64,
    ) -> Result<Vec<(Option<NodeId>, IssueStatus, FullReportRow)>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await?;
        let cols = FULL_REPORT_COLS
            .split(", ")
            .map(|c| format!("r.{}", c.trim()))
            .collect::<Vec<_>>()
            .join(", ");
        let (at, an) = after.map_or((None, None), |(t, n)| (Some(t.0), Some(n.0)));
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select {cols}, i.app_node_id, i.status::text as issue_status from issue_reports r \
             join issues i on i.tenant_id = r.tenant_id and i.node_id = r.issue_node_id \
             where r.created_at > $1 \
             and ($2::uuid is null or (r.tenant_id, r.issue_node_id) > ($2, $3)) \
             order by r.tenant_id, r.issue_node_id limit $4"
        )))
        .bind(since)
        .bind(at)
        .bind(an)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            let app: Option<Uuid> = r.try_get("app_node_id")?;
            let status: String = r.try_get("issue_status")?;
            let status = IssueStatus::parse(&status)
                .ok_or_else(|| Error::Internal(format!("issue status {status}")))?;
            out.push((app.map(NodeId), status, full_report_of(r)?));
        }
        Ok(out)
    }

    async fn try_lock_report_sweep(&self) -> Result<Option<Box<dyn Send>>> {
        let mut tx = self.pool.begin().await?;
        crate::db_pool::hold_while_idle(&mut tx).await?;
        let got: bool = sqlx::query_scalar(
            "select pg_try_advisory_xact_lock(hashtextextended('ruum.issue_report_sweep', 0))",
        )
        .fetch_one(&mut *tx)
        .await?;
        if got {
            Ok(Some(Box::new(tx)))
        } else {
            Ok(None)
        }
    }

    async fn app_name(&self, tenant: TenantId, app: NodeId) -> Result<Option<String>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let name: Option<String> = sqlx::query_scalar(
            "select name from nodes where tenant_id = $1 and id = $2 \
             and kind = 'typed' and type = $3",
        )
        .bind(tenant.0)
        .bind(app.0)
        .bind(crate::apps::NODE_TYPE)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(name)
    }

    async fn scan(
        &self,
        tenant: TenantId,
        filter: &RowFilter,
        sort: Sort,
        after: Option<&SortKey>,
        limit: usize,
    ) -> Result<Vec<IssueRow>> {
        // The order and the keyset condition of each sort ($6 the value, $7 the node). A
        // missing last occurrence comes last.
        let (order, cond) = match sort {
            Sort::Updated => (
                "i.updated_at desc, i.node_id desc",
                "(i.updated_at, i.node_id) < ($6::timestamptz, $7::uuid)",
            ),
            Sort::LastSeen => (
                "i.last_seen_at desc nulls last, i.node_id desc",
                "(case when $6::timestamptz is null \
                   then i.last_seen_at is null and i.node_id < $7::uuid \
                   else i.last_seen_at is null or (i.last_seen_at, i.node_id) < ($6, $7::uuid) end)",
            ),
            Sort::Count => (
                "i.occurrences desc, i.node_id desc",
                "(i.occurrences, i.node_id) < ($8::bigint, $7::uuid)",
            ),
            Sort::Users => (
                "i.users desc, i.node_id desc",
                "(i.users::bigint, i.node_id) < ($8::bigint, $7::uuid)",
            ),
        };
        let (time, int, node) = match after {
            None => (None, None, None),
            Some(k) => match k.value {
                KeyValue::Time(t) => (t.map(time_of).transpose()?, None, Some(k.node.0)),
                KeyValue::Int(i) => (None, Some(i), Some(k.node.0)),
            },
        };
        let sql = format!(
            "select {COLS} from issues i \
             join nodes n on n.tenant_id = i.tenant_id and n.id = i.node_id \
             where i.tenant_id = $1 and n.trashed_at is null \
             and ($2::uuid is null or i.app_node_id = $2) \
             and ($3::issue_status is null or i.status = $3) \
             and ($4::issue_source is null or i.source = $4) \
             and ($5::uuid is null or i.assignee_id = $5) \
             and ($6::timestamptz is null or $6 is not null) \
             and ($8::bigint is null or $8 is not null) \
             and ($7::uuid is null or {cond}) \
             order by {order} limit $9"
        );
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(tenant.0)
            .bind(filter.app.map(|a| a.0))
            .bind(filter.status)
            .bind(filter.source)
            .bind(filter.assignee)
            .bind(time)
            .bind(node)
            .bind(int)
            .bind(limit as i64)
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;
        rows.iter().map(row_of).collect()
    }

    async fn write_version(&self, ctx: &Context, w: VersionWrite) -> Result<Written<VersionId>> {
        let mut tx = begin_tenant(&self.pool, ctx.tenant).await?;
        let row = sqlx::query(
            "select revision, head_version, trashed_at from nodes \
             where tenant_id = $1 and id = $2 and kind = 'typed' and type = $3 for update",
        )
        .bind(ctx.tenant.0)
        .bind(w.node.0)
        .bind(super::NODE_TYPE)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(super::not_found)?;
        if row
            .try_get::<Option<OffsetDateTime>, _>("trashed_at")?
            .is_some()
        {
            return Err(in_trash());
        }
        let revision: i64 = row.try_get("revision")?;
        if w.if_revision.is_some_and(|r| r != revision) {
            return Err(precondition_failed());
        }
        let previous: Option<VersionId> = row
            .try_get::<Option<Uuid>, _>("head_version")?
            .map(VersionId);
        if previous != w.expected_head {
            return Err(changed());
        }
        // The report row first, before the journal counter: the reveal paths lock
        // `issue_reports` and then append, so every path takes the two in one order (Kimi
        // re-check 3 of X-2).
        if let Some(hold) = &w.report_hold {
            apply_report_hold(&mut tx, ctx.tenant, w.node, hold).await?;
        }
        let (bytes, hash) = crate::nodes::typed_manifest_bytes(&w.manifest);
        let version = VersionId::new();
        let now = crate::now();
        sqlx::query(
            "insert into versions (id, tenant_id, node_id, manifest, encoding, size_bytes, \
             content_hash, content_type, actor_kind, actor, on_behalf_of, created_at, \
             updated_at) values ($1, $2, $3, $4, 'typed_manifest_v1', $5, $6, \
             'application/json', $7, $8, $9, $10, $10)",
        )
        .bind(version.0)
        .bind(ctx.tenant.0)
        .bind(w.node.0)
        .bind(&bytes)
        .bind(bytes.len() as i64)
        .bind(hash.to_vec())
        .bind(ctx.actor.actor.kind)
        .bind(ctx.actor.actor.id.0)
        .bind(ctx.actor.on_behalf_of.map(|u| u.0))
        .bind(now)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "update nodes set head_version = $3, revision = revision + 1, updated_at = $4, \
             updated_kind = $5, updated_by = $6, updated_obo = $7 \
             where tenant_id = $1 and id = $2",
        )
        .bind(ctx.tenant.0)
        .bind(w.node.0)
        .bind(version.0)
        .bind(now)
        .bind(ctx.actor.actor.kind)
        .bind(ctx.actor.actor.id.0)
        .bind(ctx.actor.on_behalf_of.map(|u| u.0))
        .execute(&mut *tx)
        .await?;
        crate::providers::postgres::set_desired_version(&mut tx, ctx.tenant, w.node, version)
            .await?;
        let mut e = append(
            &mut tx,
            ctx,
            NewEntry {
                node_id: Some(w.node),
                revision: Some(revision + 1),
                event: EventType::VersionCreated,
                data: crate::nodes::typed_version_created_data(
                    version,
                    previous,
                    bytes.len(),
                    &hash,
                ),
            },
        )
        .await?;
        if let Some((from, to, reason)) = w.status_change {
            e = append(
                &mut tx,
                ctx,
                NewEntry {
                    node_id: Some(w.node),
                    revision: Some(revision + 1),
                    event: EventType::IssueStatusChanged,
                    data: json!({ "from": from, "to": to, "reason": reason }),
                },
            )
            .await?;
        }
        // The counts and the app link stay (`IssueRow::apply`): the app may have been purged
        // since the row was read.
        let r = &w.row;
        let done = sqlx::query(
            "update issues set status = $3, source = $4, template_id = $5, \
             template_version = $6, fingerprint = $7, parent_issue_id = $8, \
             deployment_id = $9, assignee_kind = $10, assignee_id = $11, muted_until = $12, \
             closed_at = $13, updated_at = $14 where tenant_id = $1 and node_id = $2",
        )
        .bind(ctx.tenant.0)
        .bind(w.node.0)
        .bind(r.status)
        .bind(r.source)
        .bind(&r.template_id)
        .bind(&r.template_version)
        .bind(&r.fingerprint)
        .bind(r.parent_issue_id)
        .bind(r.deployment_id)
        .bind(r.assignee.map(|a| a.kind.principal_kind()))
        .bind(r.assignee.map(|a| a.id))
        .bind(r.muted_until)
        .bind(r.closed_at)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        if done.rows_affected() == 0 {
            // Only the `copied` hook writes a version of an issue without a row; the service
            // refuses a change before the row exists (`store::not_ready`).
            insert(&mut tx, r).await?;
        }
        tx.commit().await?;
        Ok(Written {
            value: version,
            change: ChangeInfo {
                seq: Some(e.seq),
                actor: ctx.actor,
                at: e.at,
            },
        })
    }

    async fn remove(&self, tenant: TenantId, node: NodeId) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query("delete from issue_monitoring_files where tenant_id=$1 and node_id=$2")
            .bind(tenant.0)
            .bind(node.0)
            .execute(&mut *tx)
            .await?;
        for sql in [
            "delete from issue_reveal_requests where tenant_id = $1 and issue_node_id = $2",
            "delete from issue_reports where tenant_id = $1 and issue_node_id = $2",
            "delete from issues where tenant_id = $1 and node_id = $2",
        ] {
            sqlx::query(sql)
                .bind(tenant.0)
                .bind(node.0)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn app_purged(&self, tenant: TenantId, app: NodeId) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "update issues set app_node_id = null where tenant_id = $1 and app_node_id = $2",
        )
        .bind(tenant.0)
        .bind(app.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::secret;
    use crate::issues::reports::{MAX_RAW_COPY_HOLD, REPORTER_EMAIL_RETENTION, StoredReveal};
    use crate::mailing::outbox;
    use crate::privacy::Pseudonym;
    use crate::tenants::mail::MemoryMailer;

    async fn seed_pg_issue(pool: &PgPool, tenant: TenantId, user: UserId, issue_node: NodeId) {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "insert into tenants (id, name, kind, created_kind, created_by) \
             values ($1, 'pg-issues', 'team', 'user', $2)",
        )
        .bind(tenant.0)
        .bind(user.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query("insert into journal_counters (tenant_id, last_seq) values ($1, 0)")
            .bind(tenant.0)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "insert into users (id, tenant_id, email, email_verified, display_name) \
             values ($1, $2, $3, true, 'Tester')",
        )
        .bind(user.0)
        .bind(tenant.0)
        .bind(format!("u-{}@example.test", user.0.simple()))
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "insert into nodes (id, tenant_id, parent_id, name, kind, type, owner_id, \
             created_kind, created_by, updated_kind, updated_by) \
             values ($1, $2, null, 'bug', 'typed', 'issue', $3, 'user', $3, 'user', $3)",
        )
        .bind(issue_node.0)
        .bind(tenant.0)
        .bind(user.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        let ver = Uuid::now_v7();
        sqlx::query(
            "insert into versions (id, tenant_id, node_id, manifest, encoding, size_bytes, \
             content_hash, content_type, actor_kind, actor) \
             values ($1, $2, $3, $4, 'typed_manifest_v1', 2, $5, 'application/json', 'user', $6)",
        )
        .bind(ver)
        .bind(tenant.0)
        .bind(issue_node.0)
        .bind(b"{}".as_slice())
        .bind(vec![0u8; 32])
        .bind(user.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "insert into typed_nodes (tenant_id, node_id, type, provider, desired_version, \
             state, generation) values ($1, $2, 'issue', 'ruum.issue', $3, 'ready', 1)",
        )
        .bind(tenant.0)
        .bind(issue_node.0)
        .bind(ver)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "insert into issues (tenant_id, node_id, status, source, template_id, \
             template_version) values ($1, $2, 'open', 'report', 'gallery:issue-bug', '1.0.0')",
        )
        .bind(tenant.0)
        .bind(issue_node.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    /// Backlog T-185: one server at a time sweeps the reports, and the next one can after it.
    #[sqlx::test(migrations = "../../migrations")]
    async fn one_server_at_a_time_sweeps_the_reports(pool: PgPool) {
        let (a, b) = (PgIssueStore::new(pool.clone()), PgIssueStore::new(pool));
        let held = a.try_lock_report_sweep().await.unwrap();
        assert!(held.is_some());
        assert!(b.try_lock_report_sweep().await.unwrap().is_none());
        drop(held);
        // The rollback of the dropped transaction runs when its connection is used again.
        let mut next = None;
        for _ in 0..50 {
            next = b.try_lock_report_sweep().await.unwrap();
            if next.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(next.is_some());
    }

    /// Card PROVSAFE: one open request per field, and a limit per person and per space.
    #[sqlx::test(migrations = "../../migrations")]
    async fn a_field_is_asked_once_until_the_answer(pool: PgPool) {
        use crate::issues::tests::{REVEAL_PEOPLE, reveal_report, reveal_rules};
        let store = PgIssueStore::new(pool.clone());
        let (tenant, issue) = (TenantId::new(), NodeId::new());
        let people: Vec<UserId> = (0..REVEAL_PEOPLE).map(|_| UserId::new()).collect();
        seed_pg_issue(&pool, tenant, people[0], issue).await;
        let mut tx = begin_tenant(&pool, tenant).await.unwrap();
        for u in &people[1..] {
            sqlx::query(
                "insert into users (id, tenant_id, email, email_verified, display_name) \
                 values ($1, $2, $3, true, 'Tester')",
            )
            .bind(u.0)
            .bind(tenant.0)
            .bind(format!("u-{}@example.test", u.0.simple()))
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        store
            .insert_full_report(tenant, issue, reveal_report())
            .await
            .unwrap();
        let ctx = Context {
            tenant,
            actor: crate::actor::Actor::user(people[0]),
            scope: None,
            idempotency_key: None,
        };
        reveal_rules(&store, &ctx, &people, issue).await;
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn pg_receipt_lookup_reveal_mail_outbox_and_sweep(pool: PgPool) {
        let store = PgIssueStore::new(pool.clone());
        let tenant = TenantId::new();
        let user = UserId::new();
        let issue = NodeId::new();
        seed_pg_issue(&pool, tenant, user, issue).await;

        let now = crate::now();
        let token = secret::random_secret("ruum_rcpt_");
        let token_hash = secret::sha256(&token);
        store
            .insert_full_report(
                tenant,
                issue,
                NewFullReport {
                    visit_id: "0123456789abcdef0123456789abcdef".into(),
                    reporter: "p_pgreporter01".into(),
                    reporter_member: false,
                    reporter_email: Some("pg-reporter@example.test".into()),
                    reporter_email_delete_at: None,
                    choices: json!({ "customer": "pseudonymise" }),
                    context: json!({ "route": "/orders" }),
                    report_title: "Order failed".into(),
                    screenshot_node_id: None,
                    records: 1,
                    raw_records: serde_json::json!([]),
                    raw_copy_hold_until: Some(now + MAX_RAW_COPY_HOLD),
                    receipt_token_hash: Some(token_hash),
                    receipt_expires_at: Some(now + time::Duration::days(90)),
                    revealed: json!({}),
                    refused_fields: Vec::new(),
                    created_at: now,
                },
            )
            .await
            .unwrap();

        // Lookup through `ruum_issue_receipt_lookup` resolves to `(tenant, issue)`; unknown is None.
        assert_eq!(
            store.lookup_receipt(&token_hash, now).await.unwrap(),
            Some((tenant, issue))
        );
        let unknown_hash = secret::sha256("ruum_rcpt_not_a_real_token_000000000000000000");
        assert_eq!(
            store.lookup_receipt(&unknown_hash, now).await.unwrap(),
            None
        );

        // No plaintext token anywhere in `issue_reports`.
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let raw_row_text: String = sqlx::query_scalar(
            "select coalesce(choices::text, '') || coalesce(context::text, '') || \
             coalesce(report_title, '') || coalesce(revealed::text, '') \
             from issue_reports where tenant_id = $1 and issue_node_id = $2",
        )
        .bind(tenant.0)
        .bind(issue.0)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert!(!raw_row_text.contains(&token));

        // Create reveal request queues `issue_reveal` mail in `mail_outbox`.
        let ctx = Context {
            tenant,
            actor: Actor::user(user),
            scope: None,
            idempotency_key: None,
        };
        let req_id = Uuid::now_v7();
        let mut fields = BTreeMap::new();
        fields.insert("customer".into(), RevealFieldState::Pending);
        let queued = store
            .create_reveal_request(
                &ctx,
                &RevealRequestRow {
                    tenant_id: tenant,
                    id: req_id,
                    issue_node_id: issue,
                    fields,
                    reason: "Check failing checkout".into(),
                    requested_by: user,
                    created_at: now,
                    decided_at: None,
                },
                Some((
                    "pg-reporter@example.test".into(),
                    IssueRevealFields {
                        app_name: "Shop".into(),
                        fields: vec!["customer".into()],
                        reason: "Check failing checkout".into(),
                    },
                )),
            )
            .await
            .unwrap();
        assert!(queued);

        // Outbox worker sends the email through the mailer. The mail server takes longer than the
        // idle limit of the pool: the row lock holds, so the mail counts as sent and never goes
        // out again (card CORE-3).
        let idle = "200ms";
        let short = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect_with(
                (*pool.connect_options())
                    .clone()
                    .options([("idle_in_transaction_session_timeout", idle)]),
            )
            .await
            .unwrap();
        let mailer = SlowMailer::default();
        let round = outbox::run_once(&short, &mailer, "https://ruum.localhost")
            .await
            .unwrap();
        assert_eq!(round.sent, 1);
        let again = outbox::run_once(&pool, &mailer, "https://ruum.localhost")
            .await
            .unwrap();
        assert_eq!(again, outbox::Round::default());
        let sent = mailer.0.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].to, "pg-reporter@example.test");
        assert!(sent[0].body.contains("Shop"));
        assert!(sent[0].body.contains("Check failing checkout"));
        assert!(!sent[0].body.contains(&token));

        // Apply reveal decision: writes `issue.reveal_decided` with actor `issue_receipt`.
        let mut revealed_entries = BTreeMap::new();
        revealed_entries.insert(
            "customer".into(),
            StoredReveal {
                values: vec![json!("alice@example.test")],
                pseudonyms: vec![Pseudonym::parse("p_123456789abc").unwrap()],
                allow_agents: false,
            },
        );
        store
            .apply_reveal_decision(RevealDecisionWrite {
                tenant,
                issue_node_id: issue,
                request_id: Some(req_id),
                allowed: vec!["customer".into()],
                refused: Vec::new(),
                revealed_entries,
                now,
                expected_decision_gen: 0,
            })
            .await
            .unwrap();

        let mut tx = begin_tenant(&pool, tenant).await.unwrap();
        let j_row = sqlx::query(
            "select actor_kind::text as kind, actor, on_behalf_of, data \
             from journal where tenant_id = $1 and node_id = $2 and type = 'issue.reveal_decided'",
        )
        .bind(tenant.0)
        .bind(issue.0)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(j_row.try_get::<String, _>("kind").unwrap(), "issue_receipt");
        assert_eq!(j_row.try_get::<Uuid, _>("actor").unwrap(), issue.0);
        assert_eq!(
            j_row.try_get::<Option<Uuid>, _>("on_behalf_of").unwrap(),
            None
        );
        let j_data: Value = j_row.try_get("data").unwrap();
        assert!(!j_data.to_string().contains("alice@example.test"));
        // Field names and choices only (mutation issues-value-in-reveal-event-postgres): exactly
        // these keys, no revealed value, no pseudonym.
        let mut keys: Vec<&str> = j_data
            .as_object()
            .expect("reveal_decided data is an object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["allowed", "refused", "request_id"]);
        assert_eq!(
            j_data,
            json!({ "request_id": req_id, "allowed": ["customer"], "refused": [] })
        );
        assert!(!j_data.to_string().contains("p_123456789abc"));

        // Expire the receipt token -> lookup returns None.
        let mut tx = begin_tenant(&pool, tenant).await.unwrap();
        sqlx::query(
            "update issue_reports set receipt_expires_at = now() - interval '1 minute', \
             reporter_email_delete_at = $3 where tenant_id = $1 and issue_node_id = $2",
        )
        .bind(tenant.0)
        .bind(issue.0)
        .bind(now + REPORTER_EMAIL_RETENTION)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(store.lookup_receipt(&token_hash, now).await.unwrap(), None);

        // Sweep at +31 days deletes `reporter_email` and expires the 30-day raw-copy hold.
        let swept = store
            .sweep_reports(now + time::Duration::days(31))
            .await
            .unwrap();
        assert_eq!(swept.emails_deleted, 1);
        assert_eq!(swept.expired_holds.len(), 1);
        assert_eq!(swept.values_deleted, 0, "an open issue keeps the values");
        // 30 days after the issue closed, the shared values go; not before.
        let mut tx = begin_tenant(&pool, tenant).await.unwrap();
        sqlx::query(
            "update issues set status = 'closed', closed_at = $3 \
             where tenant_id = $1 and node_id = $2",
        )
        .bind(tenant.0)
        .bind(issue.0)
        .bind(now)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        // The shown end of a hold only moves back, and only in its own generation.
        let mut tx = begin_tenant(&pool, tenant).await.unwrap();
        sqlx::query(
            "update issue_reports set raw_copy_hold_until = $3 \
             where tenant_id = $1 and issue_node_id = $2",
        )
        .bind(tenant.0)
        .bind(issue.0)
        .bind(now + time::Duration::days(9))
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let held = store.report_full(tenant, issue).await.unwrap().unwrap();
        for (generation, days, shown) in [(1, 5, 9), (0, 5, 5), (0, 7, 5)] {
            let (generation, until) = (
                held.raw_hold_gen + generation,
                now + time::Duration::days(days),
            );
            store
                .shorten_shown_hold(tenant, issue, generation, until)
                .await
                .unwrap();
            let row = store.report_full(tenant, issue).await.unwrap().unwrap();
            let left = row.raw_copy_hold_until.unwrap() - now;
            // Postgres keeps microseconds.
            assert_eq!((left.as_seconds_f64() / 86_400.0).round(), shown as f64);
        }
        store
            .clear_shown_hold(tenant, issue, held.raw_hold_gen, now)
            .await
            .unwrap();
        // A reopen that is not committed yet keeps them, whether it locked the report's row
        // first (within 30 days of the report) or only the issue's.
        for lock_report in [true, false] {
            let mut reopen = begin_tenant(&pool, tenant).await.unwrap();
            if lock_report {
                sqlx::query(
                    "select 1 from issue_reports \
                     where tenant_id = $1 and issue_node_id = $2 for update",
                )
                .bind(tenant.0)
                .bind(issue.0)
                .execute(&mut *reopen)
                .await
                .unwrap();
            }
            let status = "update issues set status = $3::issue_status, closed_at = $4 \
                          where tenant_id = $1 and node_id = $2";
            sqlx::query(status)
                .bind(tenant.0)
                .bind(issue.0)
                .bind("open")
                .bind(None::<OffsetDateTime>)
                .execute(&mut *reopen)
                .await
                .unwrap();
            let sweeper = PgIssueStore::new(pool.clone());
            let sweep = tokio::spawn(async move {
                sweeper
                    .sweep_reports(now + time::Duration::days(40))
                    .await
                    .unwrap()
            });
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            reopen.commit().await.unwrap();
            assert_eq!(sweep.await.unwrap().values_deleted, 0, "{lock_report}");
            let row = store.report_full(tenant, issue).await.unwrap().unwrap();
            assert_ne!(row.revealed, json!({}), "a reopened issue lost its values");
            let mut tx = begin_tenant(&pool, tenant).await.unwrap();
            sqlx::query(status)
                .bind(tenant.0)
                .bind(issue.0)
                .bind("closed")
                .bind(Some(now))
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        for (days, deleted) in [(29, 0), (30, 1), (31, 0)] {
            let at = now + time::Duration::days(days);
            let swept = store.sweep_reports(at).await.unwrap();
            assert_eq!(swept.values_deleted, deleted, "day {days}");
            let row = store.report_full(tenant, issue).await.unwrap().unwrap();
            assert_eq!(row.revealed == json!({}), days >= 30, "day {days}");
        }
        let mut tx = begin_tenant(&pool, tenant).await.unwrap();
        sqlx::query(
            "update issues set status = 'open', closed_at = null \
             where tenant_id = $1 and node_id = $2",
        )
        .bind(tenant.0)
        .bind(issue.0)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();

        // The report sweep's page of recent reports (all tenants, keyset after a key).
        let recent = store
            .recent_reports(now - time::Duration::days(1), None, 10)
            .await
            .unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].1, IssueStatus::Open);
        assert_eq!(recent[0].2.issue_node_id, issue);
        let next = store
            .recent_reports(now - time::Duration::days(1), Some((tenant, issue)), 10)
            .await
            .unwrap();
        assert!(next.is_empty());
        let old = store
            .recent_reports(now + time::Duration::days(1), None, 10)
            .await
            .unwrap();
        assert!(old.is_empty());
        let after = store.report_full(tenant, issue).await.unwrap().unwrap();
        assert!(after.reporter_email.is_none());
        assert!(after.reporter_email_delete_at.is_none());
        assert!(after.raw_copy_hold_until.is_none());
    }

    /// `ruum_issue_receipt_lookup` (`docs/STEP3.md` "System lookups"): exactly
    /// `(tenant_id, issue_node_id)`, a SECURITY DEFINER body with a fixed search path that turns
    /// the system flag on for itself only, no EXECUTE for PUBLIC. Kills the mutations
    /// `issues-receipt-lookup-extra-column` and `issues-receipt-lookup-without-system-flag`.
    /// Backlog T-200 on PostgreSQL: a reopen without a hold keeps the reporter e-mail's
    /// deletion date, a reopen with a hold clears it, and clearing the shown hold of a reopened
    /// report whose raw copy is gone gives the e-mail a date again (never the hold's).
    #[sqlx::test(migrations = "../../migrations")]
    async fn pg_a_reopen_without_a_hold_keeps_the_email_deletion_date(pool: PgPool) {
        let store = PgIssueStore::new(pool.clone());
        let tenant = TenantId::new();
        let user = UserId::new();
        let issue = NodeId::new();
        seed_pg_issue(&pool, tenant, user, issue).await;
        let now = crate::now();
        store
            .insert_full_report(
                tenant,
                issue,
                NewFullReport {
                    visit_id: "0123456789abcdef0123456789abcdef".into(),
                    reporter: "p_pgreporter02".into(),
                    reporter_member: false,
                    reporter_email: Some("pg-t200@example.test".into()),
                    reporter_email_delete_at: None,
                    choices: json!({}),
                    context: json!({}),
                    report_title: "T-200".into(),
                    screenshot_node_id: None,
                    records: 0,
                    raw_records: json!([]),
                    raw_copy_hold_until: Some(now + MAX_RAW_COPY_HOLD),
                    receipt_token_hash: Some([2; 32]),
                    receipt_expires_at: None,
                    revealed: json!({}),
                    refused_fields: Vec::new(),
                    created_at: now,
                },
            )
            .await
            .unwrap();
        let change = |hold: ReportHoldChange| {
            let pool = pool.clone();
            async move {
                let mut tx = begin_tenant(&pool, tenant).await.unwrap();
                apply_report_hold(&mut tx, tenant, issue, &hold)
                    .await
                    .unwrap();
                tx.commit().await.unwrap();
            }
        };
        let delete_at = now + REPORTER_EMAIL_RETENTION;
        change(ReportHoldChange::Close {
            delete_email_at: delete_at,
        })
        .await;
        change(ReportHoldChange::Reopen { hold_until: None }).await;
        let row = store.report_full(tenant, issue).await.unwrap().unwrap();
        assert!(row.reporter_email_delete_at.is_some(), "the date stays");
        assert!(row.raw_copy_hold_until.is_none());
        let kept = row.reporter_email_delete_at.unwrap();
        assert!((kept - delete_at).abs() < time::Duration::seconds(1));
        // Close and reopen with a hold: the date goes (X-2's rule).
        change(ReportHoldChange::Close {
            delete_email_at: delete_at,
        })
        .await;
        change(ReportHoldChange::Reopen {
            hold_until: Some(now + MAX_RAW_COPY_HOLD),
        })
        .await;
        let row = store.report_full(tenant, issue).await.unwrap().unwrap();
        assert!(row.reporter_email_delete_at.is_none());
        // The race: the sync after the commit finds the copy gone.
        let again = now + time::Duration::days(2) + REPORTER_EMAIL_RETENTION;
        store
            .clear_shown_hold(tenant, issue, row.raw_hold_gen - 1, again)
            .await
            .unwrap();
        let stale = store.report_full(tenant, issue).await.unwrap().unwrap();
        assert!(
            stale.reporter_email_delete_at.is_none() && stale.raw_copy_hold_until.is_some(),
            "a stale generation changes nothing"
        );
        store
            .clear_shown_hold(tenant, issue, row.raw_hold_gen, again)
            .await
            .unwrap();
        let row = store.report_full(tenant, issue).await.unwrap().unwrap();
        assert!(row.raw_copy_hold_until.is_none());
        let date = row.reporter_email_delete_at.expect("a date again");
        assert!((date - again).abs() < time::Duration::seconds(1));
    }

    #[sqlx::test(migrations = "../../migrations")]
    async fn pg_receipt_lookup_returns_only_ids_and_sets_the_flag(pool: PgPool) {
        let store = PgIssueStore::new(pool.clone());
        let tenant = TenantId::new();
        let user = UserId::new();
        let issue = NodeId::new();
        seed_pg_issue(&pool, tenant, user, issue).await;
        let now = crate::now();
        let token = secret::random_secret("ruum_rcpt_");
        let token_hash = secret::sha256(&token);
        store
            .insert_full_report(
                tenant,
                issue,
                NewFullReport {
                    visit_id: "0123456789abcdef0123456789abcdef".into(),
                    reporter: "p_pgreporter02".into(),
                    reporter_member: false,
                    reporter_email: Some("pg-reporter2@example.test".into()),
                    reporter_email_delete_at: None,
                    choices: json!({ "customer": "pseudonymise" }),
                    context: json!({}),
                    report_title: "Order failed".into(),
                    screenshot_node_id: None,
                    records: 1,
                    raw_records: json!([]),
                    raw_copy_hold_until: Some(now + MAX_RAW_COPY_HOLD),
                    receipt_token_hash: Some(token_hash),
                    receipt_expires_at: Some(now + time::Duration::days(90)),
                    revealed: json!({}),
                    refused_fields: Vec::new(),
                    created_at: now,
                },
            )
            .await
            .unwrap();

        // Exactly two result columns, both IDs.
        let cols: Vec<(String, String)> = sqlx::query_as(
            "select p.parameter_name::text, p.data_type::text \
             from information_schema.parameters p join information_schema.routines r \
             on r.specific_name = p.specific_name \
             where r.routine_name = 'ruum_issue_receipt_lookup' and p.parameter_mode = 'OUT' \
             order by p.ordinal_position",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            cols,
            vec![
                ("tenant_id".to_string(), "uuid".to_string()),
                ("issue_node_id".to_string(), "uuid".to_string()),
            ]
        );

        // SECURITY DEFINER with a fixed search_path; the body turns the system flag on for itself.
        let (definer, config, body): (bool, Vec<String>, String) = sqlx::query_as(
            "select prosecdef, coalesce(proconfig, '{}'), prosrc from pg_proc \
             where proname = 'ruum_issue_receipt_lookup'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(definer, "the lookup runs as its owner");
        assert!(
            config
                .iter()
                .any(|c| c == "search_path=pg_catalog, pg_temp"),
            "{config:?}"
        );
        assert!(body.contains("set_config('ruum.system', 'on', true)"));
        let public: bool = sqlx::query_scalar(
            "select has_function_privilege('public', 'ruum_issue_receipt_lookup(bytea)', \
             'execute')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!public, "PUBLIC may execute the lookup");

        // A call in a transaction without a tenant: the whole row is the two IDs, and the flag
        // does not leak to the rest of the transaction. Under FORCE row-level security (the test
        // role is not a superuser in CI) only the flag the body sets finds the row.
        let mut tx = pool.begin().await.unwrap();
        let row = sqlx::query("select * from ruum_issue_receipt_lookup($1)")
            .bind(&token_hash[..])
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(row.len(), 2, "the lookup returns exactly two columns");
        assert_eq!(row.try_get::<Uuid, _>(0).unwrap(), tenant.0);
        assert_eq!(row.try_get::<Uuid, _>(1).unwrap(), issue.0);
        let flag: Option<String> =
            sqlx::query_scalar("select current_setting('ruum.system', true)")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_ne!(flag.as_deref(), Some("on"));
        let superuser: bool =
            sqlx::query_scalar("select rolsuper from pg_roles where rolname = current_user")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        if !superuser {
            let rows: i64 = sqlx::query_scalar("select count(*) from issue_reports")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            assert_eq!(
                rows, 0,
                "a transaction without a tenant reads no report row"
            );
        }
        tx.rollback().await.unwrap();
    }

    /// A `mail_outbox` row of a kind this release does not know (a newer release's row during a
    /// rolling deploy, or one left after a rollback) is postponed, and given up with its payload
    /// deleted once it is older than `GIVE_UP_HOURS` (review of X-2, note N2).
    #[sqlx::test(migrations = "../../migrations")]
    async fn pg_outbox_unknown_kind_is_postponed_then_given_up(pool: PgPool) {
        let tenant = TenantId::new();
        let user = UserId::new();
        let issue = NodeId::new();
        seed_pg_issue(&pool, tenant, user, issue).await;
        // This database is the test's own: drop the kind check to write a kind of "a newer
        // release".
        sqlx::query("alter table mail_outbox drop constraint mail_outbox_kind_check")
            .execute(&pool)
            .await
            .unwrap();
        let (fresh, old) = (Uuid::now_v7(), Uuid::now_v7());
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        for (id, age_hours) in [(fresh, 1i32), (old, outbox::GIVE_UP_HOURS as i32 + 1)] {
            sqlx::query(
                "insert into mail_outbox (tenant_id, id, kind, to_email, payload, created_at) \
                 values ($1, $2, 'future_kind', 'someone@example.test', '{\"x\": 1}', \
                 now() - make_interval(hours => $3))",
            )
            .bind(tenant.0)
            .bind(id)
            .bind(age_hours)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();

        let mailer = MemoryMailer::default();
        let round = outbox::run_once(&pool, &mailer, "https://ruum.localhost")
            .await
            .unwrap();
        assert_eq!(round.sent, 0);
        assert_eq!(round.dropped, 0);
        assert_eq!(round.given_up, 1);
        assert!(mailer.sent().is_empty());

        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let rows: Vec<(Uuid, bool, bool, bool, bool)> = sqlx::query_as(
            "select id, given_up_at is not null, dropped_at is not null, payload is null, \
             next_attempt_at > now() from mail_outbox where tenant_id = $1 order by id",
        )
        .bind(tenant.0)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let get = |id: Uuid| *rows.iter().find(|r| r.0 == id).unwrap();
        // The fresh row waits for a worker that knows its kind, payload kept.
        assert_eq!(get(fresh), (fresh, false, false, false, true));
        // The old row is given up and its payload deleted.
        let (_, given_up, dropped, payload_gone, _) = get(old);
        assert!(given_up && !dropped && payload_gone);
    }

    /// A mail server that takes a second for each mail.
    #[derive(Default)]
    struct SlowMailer(MemoryMailer);

    #[async_trait]
    impl crate::tenants::mail::Mailer for SlowMailer {
        async fn send(&self, mail: crate::tenants::mail::Mail) -> Result<()> {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            self.0.send(mail).await
        }
    }

    /// Runs the statements in one transaction as the system.
    async fn system_batch(pool: &PgPool, statements: &[(&str, &[Uuid])]) {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        for (sql, binds) in statements {
            let mut q = sqlx::query(sqlx::AssertSqlSafe((*sql).to_owned()));
            for b in *binds {
                q = q.bind(*b);
            }
            q.execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
    }

    async fn system_exec(pool: &PgPool, sql: &str, binds: &[Uuid]) {
        system_batch(pool, &[(sql, binds)]).await;
    }

    fn t231_row(now: OffsetDateTime) -> NewFullReport {
        NewFullReport {
            visit_id: "0123456789abcdef0123456789abcdef".into(),
            reporter: "p_pgreporter01".into(),
            reporter_member: true,
            reporter_email: None,
            reporter_email_delete_at: None,
            choices: json!({}),
            context: json!({}),
            report_title: "Late".into(),
            screenshot_node_id: None,
            records: 0,
            raw_records: json!([]),
            raw_copy_hold_until: None,
            receipt_token_hash: None,
            receipt_expires_at: None,
            revealed: json!({}),
            refused_fields: Vec::new(),
            created_at: now,
        }
    }

    /// Backlog T-231 (Kimi re-check of REPORT-4): a report row is written only for a live issue
    /// younger than the filing deadline, so the report sweep, which removes issues three times
    /// older, never races a filing; a trashed issue gets no row either.
    #[sqlx::test(migrations = "../../migrations")]
    async fn pg_a_report_row_needs_a_live_new_issue(pool: PgPool) {
        let store = PgIssueStore::new(pool.clone());
        let mut seeded = Vec::new();
        for _ in 0..3 {
            let (tenant, user, node) = (TenantId::new(), UserId::new(), NodeId::new());
            seed_pg_issue(&pool, tenant, user, node).await;
            seeded.push((tenant, node));
        }
        let [(t_late, late), (t_trashed, trashed), (t_fresh, fresh)] = seeded[..] else {
            unreachable!()
        };
        system_exec(
            &pool,
            "update nodes set created_at = now() - interval '6 minutes' \
             where tenant_id = $1 and id = $2",
            &[t_late.0, late.0],
        )
        .await;
        system_exec(
            &pool,
            "update nodes set trashed_at = now(), trash_root = id where tenant_id = $1 and id = $2",
            &[t_trashed.0, trashed.0],
        )
        .await;
        let now = crate::now();
        for (t, n) in [(t_late, late), (t_trashed, trashed)] {
            let e = store
                .insert_full_report(t, n, t231_row(now))
                .await
                .unwrap_err();
            assert!(
                matches!(&e, Error::Api(a) if a.code == crate::error::ErrorCode::Conflict),
                "{e:?}"
            );
            assert!(store.report_full(t, n).await.unwrap().is_none());
        }
        store
            .insert_full_report(t_fresh, fresh, t231_row(now))
            .await
            .unwrap();
        assert!(store.report_full(t_fresh, fresh).await.unwrap().is_some());
    }

    /// Backlog T-231: the report sweep's candidates are `report` issues without their row that
    /// their app made and nobody else changed (node and journal), older than `before`.
    #[sqlx::test(migrations = "../../migrations")]
    async fn pg_unfinished_reports_are_only_untouched_app_issues(pool: PgPool) {
        let store = PgIssueStore::new(pool.clone());
        let (tenant, user, other) = (TenantId::new(), UserId::new(), NodeId::new());
        seed_pg_issue(&pool, tenant, user, other).await;
        let app = NodeId::new();
        let ver = Uuid::now_v7();
        system_batch(
            &pool,
            &[
                (
                    "insert into nodes (id, tenant_id, parent_id, name, kind, type, owner_id, \
                     created_kind, created_by, updated_kind, updated_by) \
                     values ($2, $1, $4, 'app', 'typed', 'webapp', $3, 'user', $3, 'user', $3)",
                    &[tenant.0, app.0, user.0, other.0],
                ),
                (
                    "insert into versions (id, tenant_id, node_id, manifest, encoding, size_bytes, \
                     content_hash, content_type, actor_kind, actor) \
                     values ($3, $1, $2, '\\x7b7d', 'typed_manifest_v1', 2, \
                     '\\x0000000000000000000000000000000000000000000000000000000000000000', \
                     'application/json', 'user', $4)",
                    &[tenant.0, app.0, ver, user.0],
                ),
                (
                    "insert into typed_nodes (tenant_id, node_id, type, provider, desired_version, \
                     state, generation) values ($1, $2, 'webapp', 'ruum.webapp', $3, 'ready', 1)",
                    &[tenant.0, app.0, ver],
                ),
                (
                    "insert into apps (tenant_id, node_id, slug) values ($1, $2, 'pg-reported')",
                    &[tenant.0, app.0],
                ),
            ],
        )
        .await;
        let mut issues = Vec::new();
        for _ in 0..2 {
            let n = NodeId::new();
            let v = Uuid::now_v7();
            system_batch(
                &pool,
                &[
                    (
                        "insert into nodes (id, tenant_id, parent_id, name, kind, type, owner_id, \
                         created_kind, created_by, updated_kind, updated_by, created_at) \
                         values ($2, $1, $4, $2::text, 'typed', 'issue', $5, 'app', $3, 'app', $3, \
                         now() - interval '1 hour')",
                        &[tenant.0, n.0, app.0, other.0, user.0],
                    ),
                    (
                        "insert into versions (id, tenant_id, node_id, manifest, encoding, \
                         size_bytes, content_hash, content_type, actor_kind, actor) \
                         values ($3, $1, $2, '\\x7b7d', 'typed_manifest_v1', 2, \
                         '\\x0000000000000000000000000000000000000000000000000000000000000000', \
                         'application/json', 'app', $4)",
                        &[tenant.0, n.0, v, app.0],
                    ),
                    (
                        "insert into typed_nodes (tenant_id, node_id, type, provider, \
                         desired_version, state, generation) \
                         values ($1, $2, 'issue', 'ruum.issue', $3, 'ready', 1)",
                        &[tenant.0, n.0, v],
                    ),
                    (
                        "insert into issues (tenant_id, node_id, status, source, template_id, \
                         template_version, app_node_id) \
                         values ($1, $2, 'open', 'report', 'gallery:issue-bug', '1.0.0', $3)",
                        &[tenant.0, n.0, app.0],
                    ),
                ],
            )
            .await;
            issues.push(n);
        }
        let before = crate::now() - time::Duration::minutes(15);
        let mut got = store.unfinished_reports(before, 10).await.unwrap();
        got.sort();
        let mut want = vec![(tenant, issues[0], app), (tenant, issues[1], app)];
        want.sort();
        assert_eq!(got, want);
        // Not yet old enough.
        assert!(
            store
                .unfinished_reports(crate::now() - time::Duration::hours(2), 10)
                .await
                .unwrap()
                .is_empty()
        );
        // A person changed one of them (a journal entry of the node): it is no candidate.
        system_exec(
            &pool,
            "insert into journal (tenant_id, seq, node_id, type, actor_kind, actor) \
             values ($1, 1, $2, 'tag.attached', 'user', $3)",
            &[tenant.0, issues[0].0, user.0],
        )
        .await;
        assert_eq!(
            store.unfinished_reports(before, 10).await.unwrap(),
            vec![(tenant, issues[1], app)]
        );
        // An issue as old as the journal's retention is none: the entry of a person who touched
        // it can be gone (card ERASE-1).
        for (age, found) in [("80 days", 1), ("90 days", 0), ("1 hour", 1)] {
            system_exec(
                &pool,
                &format!(
                    "update nodes set created_at = now() - interval '{age}' \
                     where tenant_id = $1 and id = $2"
                ),
                &[tenant.0, issues[1].0],
            )
            .await;
            let got = store.unfinished_reports(before, 10).await.unwrap();
            assert_eq!(got.len(), found, "{age}");
        }
        // The app's own trash (a discard that stopped before its purge) is still one; a node
        // in the trash under another root (a purged tombstone, a folder's trash) is not.
        system_exec(
            &pool,
            "update nodes set trashed_at = now(), trash_root = id where tenant_id = $1 and id = $2",
            &[tenant.0, issues[1].0],
        )
        .await;
        assert_eq!(
            store.unfinished_reports(before, 10).await.unwrap(),
            vec![(tenant, issues[1], app)]
        );
        system_exec(
            &pool,
            "update nodes set trash_root = $3 where tenant_id = $1 and id = $2",
            &[tenant.0, issues[1].0, other.0],
        )
        .await;
        assert!(
            store
                .unfinished_reports(before, 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    fn counts(n: i64, users: &[&str]) -> super::super::errors::Counts {
        let now = crate::now();
        super::super::errors::Counts {
            n,
            first: now,
            last: now,
            version: None,
            users: users.iter().map(|u| (*u).to_owned()).collect(),
            hours: [(now.unix_timestamp().div_euclid(3600), n)].into(),
        }
    }

    /// Review of O-3a, findings 1 and 6, and the note on retry safety: counts keep a sketch of
    /// the users with no pseudonym in the row, a retried batch counts once, and the retry rows
    /// of stopped workers go.
    #[sqlx::test(migrations = "../../migrations")]
    async fn pg_error_counts_keep_no_pseudonym_retry_once_and_sweep_worker_rows(pool: PgPool) {
        let store = PgIssueStore::new(pool.clone());
        let tenant = TenantId::new();
        let user = UserId::new();
        let issue = NodeId::new();
        seed_pg_issue(&pool, tenant, user, issue).await;
        let writer = Uuid::now_v7();
        let stale = Uuid::now_v7();
        system_exec(
            &pool,
            "insert into issue_counter_workers (tenant_id, writer, last_batch, updated_at) \
             values ($1, $2, $2, now() - interval '2 days')",
            &[tenant.0, stale],
        )
        .await;
        let batch = Uuid::now_v7();
        let first = counts(3, &["p_pgseenuser01", "p_pgseenuser02"]);
        store
            .count_errors(tenant, issue, writer, batch, &first)
            .await
            .unwrap();
        // An ambiguous commit is retried with the same batch: it counts once.
        store
            .count_errors(tenant, issue, writer, batch, &first)
            .await
            .unwrap();
        store
            .count_errors(
                tenant,
                issue,
                writer,
                Uuid::now_v7(),
                &counts(1, &["p_pgseenuser02", "p_pgseenuser03"]),
            )
            .await
            .unwrap();
        let row = store.get(tenant, issue).await.unwrap().unwrap();
        assert_eq!(row.occurrences, 4);
        assert_eq!(row.users, 3);
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local ruum.system = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let (sketch, writers): (String, Vec<Uuid>) = sqlx::query_as(
            "select (select error_users::text from issues where tenant_id = $1 and node_id = $2), \
             (select coalesce(array_agg(writer), '{}') from issue_counter_workers where tenant_id = $1)",
        )
        .bind(tenant.0)
        .bind(issue.0)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert!(!sketch.contains("p_pgseenuser"));
        assert_eq!(sketch.matches(',').count(), 2);
        assert_eq!(writers, vec![writer]);
        store.retire_counter_writer(tenant, writer).await.unwrap();
        let mut tx = begin_tenant(&pool, tenant).await.unwrap();
        let left: i64 = sqlx::query_scalar("select count(*) from issue_counter_workers")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(left, 0);
    }

    /// Kimi re-check 4, finding 3: the kept node ID of a fingerprint is replaced when its node
    /// is gone (a purge by the previous release leaves the row), and kept while it exists.
    #[sqlx::test(migrations = "../../migrations")]
    async fn pg_monitoring_node_is_replaced_when_its_node_is_gone(pool: PgPool) {
        let store = PgIssueStore::new(pool.clone());
        let tenant = TenantId::new();
        let user = UserId::new();
        let issue = NodeId::new();
        seed_pg_issue(&pool, tenant, user, issue).await;
        let app = NodeId::new();
        let ver = Uuid::now_v7();
        system_batch(
            &pool,
            &[
                (
                    "insert into nodes (id, tenant_id, parent_id, name, kind, type, owner_id, \
                     created_kind, created_by, updated_kind, updated_by) \
                     values ($2, $1, $4, 'app', 'typed', 'webapp', $3, 'user', $3, 'user', $3)",
                    &[tenant.0, app.0, user.0, issue.0],
                ),
                (
                    "insert into versions (id, tenant_id, node_id, manifest, encoding, size_bytes, \
                     content_hash, content_type, actor_kind, actor) \
                     values ($3, $1, $2, '\\x7b7d', 'typed_manifest_v1', 2, \
                     '\\x0000000000000000000000000000000000000000000000000000000000000000', \
                     'application/json', 'user', $4)",
                    &[tenant.0, app.0, ver, user.0],
                ),
                (
                    "insert into typed_nodes (tenant_id, node_id, type, provider, desired_version, \
                     state, generation) values ($1, $2, 'webapp', 'ruum.webapp', $3, 'ready', 1)",
                    &[tenant.0, app.0, ver],
                ),
                (
                    "insert into apps (tenant_id, node_id, slug) values ($1, $2, 'pg-monitored')",
                    &[tenant.0, app.0],
                ),
            ],
        )
        .await;
        let fp = "0123456789abcdef0123456789abcdef";
        let first = store.monitoring_node(tenant, app, fp).await.unwrap();
        // Not created yet: a later call may take another ID.
        let id = store.monitoring_node(tenant, app, fp).await.unwrap();
        assert_ne!(first, id);
        system_exec(
            &pool,
            "insert into nodes (id, tenant_id, parent_id, name, kind, owner_id, \
             created_kind, created_by, updated_kind, updated_by) \
             values ($2, $1, $4, 'group', 'folder', $3, 'user', $3, 'user', $3)",
            &[tenant.0, id.0, user.0, issue.0],
        )
        .await;
        assert_eq!(store.monitoring_node(tenant, app, fp).await.unwrap(), id);
        // The previous release purges the node and does not know the mapping.
        system_exec(
            &pool,
            "delete from nodes where tenant_id = $1 and id = $2",
            &[tenant.0, id.0],
        )
        .await;
        let again = store.monitoring_node(tenant, app, fp).await.unwrap();
        assert_ne!(again, id);
    }
}
