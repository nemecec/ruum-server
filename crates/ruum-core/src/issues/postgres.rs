//! The Postgres [`IssueStore`] (tables `issues` and `issue_reports` of migration 0011). Every
//! statement runs in a transaction with the tenant set (`ruum.tenant_id`, row-level security)
//! and filters by `tenant_id` too.

use super::store::{
    IssueRow, IssueStore, KeyValue, NewReport, ReportRow, RowFilter, Sort, SortKey, VersionWrite,
    changed, in_trash, issue_created_data, precondition_failed,
};
use super::{Assignee, AssigneeKind, IssueSource, IssueStatus};
use crate::actor::{Context, PrincipalKind};
use crate::error::{Error, Result};
use crate::ids::{NodeId, TenantId, UserId, VersionId};
use crate::journal::postgres::{append, begin_tenant};
use crate::journal::{ChangeInfo, EventType, NewEntry, Written};
use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use time::OffsetDateTime;
use uuid::Uuid;

/// See the module docs.
pub struct PgIssueStore {
    pool: PgPool,
}

impl PgIssueStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

const COLS: &str = "i.tenant_id, i.node_id, i.status, i.source, i.template_id, \
    i.template_version, i.app_node_id, i.fingerprint, i.parent_issue_id, i.deployment_id, \
    i.assignee_kind, i.assignee_id, i.occurrences, i.users, i.first_seen_at, i.last_seen_at, \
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
             choices, context, screenshot_node_id, records, raw_copy_hold_until \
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
        }))
    }

    async fn insert_report(&self, tenant: TenantId, node: NodeId, r: NewReport) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query(
            "insert into issue_reports (tenant_id, issue_node_id, visit_id, reporter, \
             reporter_member, choices, context, records) values ($1, $2, $3, $4, $5, $6, $7, $8)",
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
