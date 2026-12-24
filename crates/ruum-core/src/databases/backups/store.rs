//! Snapshot metadata and the restore journal. The sweep reads candidate IDs as the
//! system, then rechecks ownership, retention and the newest restore under the database lock.

use super::*;
use crate::actor::{Actor, PrincipalRef};
use crate::ids::UserId;
use crate::journal::JournalEntry;
use crate::journal::postgres::begin_tenant;
use sqlx::Row;

/// The facts beside the data at a restore point (card MAIL-1, migration 0077). A field is `None`
/// when the point does not know it (a point of an earlier release).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PointFacts {
    /// The classes that people had given the live columns.
    pub classes: Option<Vec<classes::kept::KeptClass>>,
    /// The IDs of the applied migration rows.
    pub applied: Option<Vec<Uuid>>,
}

/// Keeps the facts of the restore point `point` with it, in the transaction that wrote its row:
/// every writer of a `database_restore_points` row calls it.
pub(in crate::databases) async fn pg_keep_point_facts(
    conn: &mut sqlx::PgConnection,
    tenant: TenantId,
    node: NodeId,
    point: Uuid,
) -> Result<()> {
    let rows = classes::postgres::read_rows(conn, tenant, node).await?;
    let manifest: Option<serde_json::Value> = sqlx::query_scalar(
        "select convert_from(v.manifest, 'UTF8')::jsonb from typed_nodes t \
         join versions v on v.tenant_id = t.tenant_id and v.id = t.desired_version \
         where t.tenant_id = $1 and t.node_id = $2 and v.encoding = 'typed_manifest_v1'",
    )
    .bind(tenant)
    .bind(node)
    .fetch_optional(&mut *conn)
    .await?;
    let manifest = query::manifest_classes(&manifest.unwrap_or_default());
    let kept = classes::kept::kept_classes(rows.iter().filter(|r| r.is_live()), &manifest);
    sqlx::query(
        "update database_restore_points set column_classes = $4, applied_migrations = \
         (select coalesce(array_agg(m.id), '{}') from database_migrations m \
          where m.tenant_id = $1 and m.node_id = $2 and m.status = 'applied') \
         where tenant_id = $1 and node_id = $2 and id = $3",
    )
    .bind(tenant)
    .bind(node)
    .bind(point)
    .bind(sqlx::types::Json(kept))
    .execute(conn)
    .await?;
    Ok(())
}

/// The facts of a restore point of `node`, in the caller's transaction; none for a point that the
/// database does not have.
pub(in crate::databases) async fn pg_point_facts(
    conn: &mut sqlx::PgConnection,
    tenant: TenantId,
    node: NodeId,
    point: Uuid,
) -> Result<PointFacts> {
    let row = sqlx::query(
        "select column_classes, applied_migrations from database_restore_points \
         where tenant_id = $1 and node_id = $2 and id = $3",
    )
    .bind(tenant)
    .bind(node)
    .bind(point)
    .fetch_optional(conn)
    .await?;
    let Some(row) = row else {
        return Ok(PointFacts::default());
    };
    Ok(PointFacts {
        classes: row
            .try_get::<Option<sqlx::types::Json<Vec<classes::kept::KeptClass>>>, _>(
                "column_classes",
            )?
            .map(|j| j.0),
        applied: row.try_get("applied_migrations")?,
    })
}

impl MemoryDatabaseStore {
    /// Forgets what a masked branch was masked with, as if an earlier release had made it (tests).
    #[cfg(test)]
    pub(crate) fn forget_masked_as(&self, tenant: TenantId, node: NodeId) {
        self.lock().masked_as.remove(&(tenant, node));
    }

    /// Sets the classes that a masked branch was masked with (tests).
    #[cfg(test)]
    pub(crate) fn set_masked_as(
        &self,
        tenant: TenantId,
        node: NodeId,
        columns: Vec<classes::kept::MaskedColumn>,
    ) {
        self.lock().masked_as.insert((tenant, node), columns);
    }

    /// [`pg_keep_point_facts`] in the memory store; takes its lock.
    pub(in crate::databases) fn keep_point_facts(
        &self,
        tenant: TenantId,
        node: NodeId,
        point: Uuid,
    ) {
        let rows = self.columns.rows_of(tenant, node);
        let head = self
            .typed
            .live_rows(tenant, NODE_TYPE)
            .into_iter()
            .find(|t| t.node_id == node)
            .map(|t| t.desired_version);
        let mut inner = self.lock();
        let manifest = head
            .and_then(|v| {
                let own = inner.manifests.get(&(tenant, v)).cloned();
                own.or_else(|| self.typed.manifest(tenant, v))
            })
            .unwrap_or_default();
        let applied = inner
            .migrations
            .iter()
            .filter(|m| {
                m.tenant_id == tenant
                    && m.node_id == node
                    && m.status == migrations::MigrationStatus::Applied
            })
            .map(|m| m.id)
            .collect();
        inner.point_facts.insert(
            point,
            PointFacts {
                classes: Some(classes::kept::kept_classes(
                    rows.iter().filter(|r| r.is_live()),
                    &query::manifest_classes(&manifest),
                )),
                applied: Some(applied),
            },
        );
    }
}

#[async_trait]
pub trait BackupStore: Send + Sync {
    /// The classes and the applied migrations of a restore point of `node` ([`PointFacts`]).
    async fn point_facts(&self, tenant: TenantId, node: NodeId, point: Uuid) -> Result<PointFacts>;
    async fn save_point(
        &self,
        ctx: &Context,
        node: NodeId,
        reason: &str,
        label: Option<&str>,
        mark: &RestorePointMark,
    ) -> Result<Uuid>;
    async fn points(
        &self,
        tenant: TenantId,
        node: NodeId,
        after: Option<(OffsetDateTime, Uuid)>,
        limit: i64,
        id: Option<Uuid>,
    ) -> Result<Vec<RestorePointRow>>;
    /// The live (not dropped) restore points of a database with this reason.
    async fn count_points(&self, tenant: TenantId, node: NodeId, reason: &str) -> Result<i64>;
    async fn branch_ready_time(
        &self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Option<OffsetDateTime>>;
    async fn record_restore(
        &self,
        ctx: &Context,
        job: &RestoreJob,
        outcome: Option<bool>,
    ) -> Result<JournalEntry>;
    /// The worker's outcome of its restore: like `record_restore` with an outcome, but refused
    /// (`404`) once a recovery claimed the job.
    async fn record_worker_outcome(
        &self,
        ctx: &Context,
        job: &RestoreJob,
        ok: bool,
    ) -> Result<JournalEntry>;
    /// A recovery claims an unfinished job before it rolls back (again). False when the job is
    /// finished already.
    async fn claim_recovery(&self, tenant: TenantId, source: NodeId, id: Uuid) -> Result<bool>;
    async fn protected_point(&self, tenant: TenantId, node: NodeId) -> Result<Option<Uuid>>;
    async fn snapshot_databases(&self) -> Result<Vec<(TenantId, NodeId)>>;
    async fn forget_point(&self, tenant: TenantId, node: NodeId, id: Uuid) -> Result<()>;
    async fn unfinished_restores(&self) -> Result<Vec<(TenantId, NodeId, Uuid)>>;
    async fn unfinished_restore(
        &self,
        tenant: TenantId,
        source: NodeId,
        id: Uuid,
    ) -> Result<Option<RestoreJob>>;
    async fn set_preparing(&self, tenant: TenantId, node: NodeId, preparing: bool) -> Result<()>;
    async fn restoring(&self, tenant: TenantId, target: NodeId) -> Result<bool>;
}

fn newest(jobs: &[(RestoreJob, Option<bool>)], tenant: TenantId, node: NodeId) -> Option<Uuid> {
    jobs.iter()
        .rev()
        .find(|(j, _)| j.tenant == tenant && j.source == node)
        .and_then(|(j, _)| j.before)
}

#[async_trait]
impl BackupStore for MemoryDatabaseStore {
    async fn point_facts(&self, tenant: TenantId, node: NodeId, point: Uuid) -> Result<PointFacts> {
        let inner = self.lock();
        let ours = inner
            .restore_points
            .iter()
            .any(|p| p.tenant_id == tenant && p.node_id == node && p.id == point);
        Ok(ours
            .then(|| inner.point_facts.get(&point).cloned())
            .flatten()
            .unwrap_or_default())
    }

    async fn save_point(
        &self,
        ctx: &Context,
        node: NodeId,
        reason: &str,
        label: Option<&str>,
        mark: &RestorePointMark,
    ) -> Result<Uuid> {
        migrations::store::mem_insert_restore_point(self, ctx, node, reason, label, mark)
    }

    async fn points(
        &self,
        tenant: TenantId,
        node: NodeId,
        after: Option<(OffsetDateTime, Uuid)>,
        limit: i64,
        id: Option<Uuid>,
    ) -> Result<Vec<RestorePointRow>> {
        let inner = self.lock();
        let mut points: Vec<_> = inner
            .restore_points
            .iter()
            .filter(|p| {
                p.tenant_id == tenant
                    && p.node_id == node
                    && !inner.dropped_points.contains(&p.id)
                    && id.is_none_or(|id| id == p.id)
                    && after.is_none_or(|key| (p.at, p.id) < key)
            })
            .cloned()
            .collect();
        points.sort_by_key(|p| std::cmp::Reverse((p.at, p.id)));
        points.truncate(limit as usize);
        Ok(points)
    }

    async fn count_points(&self, tenant: TenantId, node: NodeId, reason: &str) -> Result<i64> {
        let inner = self.lock();
        Ok(inner
            .restore_points
            .iter()
            .filter(|p| {
                p.tenant_id == tenant
                    && p.node_id == node
                    && p.reason == reason
                    && !inner.dropped_points.contains(&p.id)
            })
            .count() as i64)
    }

    async fn branch_ready_time(
        &self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Option<OffsetDateTime>> {
        Ok(self.typed.get(tenant, node).await?.and_then(|row| {
            row.provider_state["first_ready_at"]
                .as_str()?
                .parse()
                .ok()
                .and_then(|n| OffsetDateTime::from_unix_timestamp_nanos(n).ok())
        }))
    }

    async fn record_restore(
        &self,
        ctx: &Context,
        job: &RestoreJob,
        outcome: Option<bool>,
    ) -> Result<JournalEntry> {
        let revision = self
            .nodes
            .peek(job.source)
            .filter(|n| n.tenant_id == ctx.tenant)
            .ok_or_else(|| Error::not_found("database"))?
            .revision;
        let mut inner = self.lock();
        if outcome.is_some() {
            let item = inner
                .restores
                .iter_mut()
                .find(|(j, state)| j.tenant == ctx.tenant && j.id == job.id && state.is_none())
                .ok_or_else(|| Error::not_found("running restore"))?;
            item.1 = outcome;
            // A failed publish's restore (card W-3a-m): the rows of the migrations it undid
            // become `rolled_back` with the outcome, never apart from it.
            if outcome == Some(true) {
                let ids = job.rolled_back_migrations();
                for m in &mut inner.migrations {
                    if m.tenant_id == ctx.tenant
                        && m.node_id == job.source
                        && ids.contains(&m.id)
                        && matches!(
                            m.status,
                            migrations::MigrationStatus::Applied
                                | migrations::MigrationStatus::Failed
                        )
                    {
                        m.status = migrations::MigrationStatus::RolledBack;
                    }
                }
                // The history follows the data (card MAIL-1, DATABASES-5), as on Postgres.
                let known = inner
                    .point_facts
                    .get(&job.point)
                    .and_then(|f| f.applied.clone());
                if let (true, Some(applied)) = (job.source == job.target, known) {
                    for m in &mut inner.migrations {
                        if m.tenant_id != ctx.tenant || m.node_id != job.source {
                            continue;
                        }
                        use migrations::MigrationStatus::{Applied, RolledBack};
                        match (m.status, applied.contains(&m.id)) {
                            (Applied, false) => m.status = RolledBack,
                            (RolledBack, true) => m.status = Applied,
                            _ => {}
                        }
                    }
                }
            }
        } else {
            inner.restore_preparing.remove(&(ctx.tenant, job.source));
            inner.restores.push((job.clone(), None));
        }
        self.journal.append(ctx, job.entry(outcome, revision))
    }

    async fn record_worker_outcome(
        &self,
        ctx: &Context,
        job: &RestoreJob,
        ok: bool,
    ) -> Result<JournalEntry> {
        if self.lock().restore_claims.contains(&job.id) {
            return Err(Error::not_found("running restore"));
        }
        self.record_restore(ctx, job, Some(ok)).await
    }

    async fn claim_recovery(&self, tenant: TenantId, source: NodeId, id: Uuid) -> Result<bool> {
        let mut inner = self.lock();
        let open = inner
            .restores
            .iter()
            .any(|(j, s)| j.tenant == tenant && j.source == source && j.id == id && s.is_none());
        if open {
            inner.restore_claims.insert(id);
        }
        Ok(open)
    }

    async fn protected_point(&self, tenant: TenantId, node: NodeId) -> Result<Option<Uuid>> {
        Ok(newest(&self.lock().restores, tenant, node))
    }

    async fn snapshot_databases(&self) -> Result<Vec<(TenantId, NodeId)>> {
        Ok(self.lock().rows.keys().copied().collect())
    }

    async fn forget_point(&self, tenant: TenantId, node: NodeId, id: Uuid) -> Result<()> {
        let mut inner = self.lock();
        if inner
            .restore_points
            .iter()
            .any(|p| (p.tenant_id, p.node_id, p.id) == (tenant, node, id))
        {
            inner.dropped_points.insert(id);
            // The kept classes go with the snapshot, as in Postgres.
            if let Some(f) = inner.point_facts.get_mut(&id) {
                f.classes = None;
            }
        }
        Ok(())
    }

    async fn unfinished_restores(&self) -> Result<Vec<(TenantId, NodeId, Uuid)>> {
        Ok(self
            .lock()
            .restores
            .iter()
            .filter(|(_, s)| s.is_none())
            .map(|(j, _)| (j.tenant, j.source, j.id))
            .collect())
    }

    async fn unfinished_restore(
        &self,
        tenant: TenantId,
        source: NodeId,
        id: Uuid,
    ) -> Result<Option<RestoreJob>> {
        Ok(self
            .lock()
            .restores
            .iter()
            .find(|(j, s)| j.tenant == tenant && j.source == source && j.id == id && s.is_none())
            .map(|(j, _)| j.clone()))
    }

    async fn set_preparing(&self, tenant: TenantId, node: NodeId, preparing: bool) -> Result<()> {
        let mut inner = self.lock();
        if preparing {
            inner.restore_preparing.insert((tenant, node));
        } else {
            inner.restore_preparing.remove(&(tenant, node));
        }
        Ok(())
    }

    async fn restoring(&self, tenant: TenantId, target: NodeId) -> Result<bool> {
        let inner = self.lock();
        Ok(inner.restore_preparing.contains(&(tenant, target))
            || inner
                .restores
                .iter()
                .any(|(j, s)| j.tenant == tenant && j.target == target && s.is_none()))
    }
}

#[async_trait]
impl BackupStore for PgDatabaseStore {
    async fn point_facts(&self, tenant: TenantId, node: NodeId, point: Uuid) -> Result<PointFacts> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let facts = pg_point_facts(&mut tx, tenant, node, point).await?;
        tx.commit().await?;
        Ok(facts)
    }

    async fn save_point(
        &self,
        ctx: &Context,
        node: NodeId,
        reason: &str,
        label: Option<&str>,
        mark: &RestorePointMark,
    ) -> Result<Uuid> {
        migrations::store::pg_insert_restore_point(&self.pool, ctx, node, reason, label, mark).await
    }

    async fn points(
        &self,
        tenant: TenantId,
        node: NodeId,
        after: Option<(OffsetDateTime, Uuid)>,
        limit: i64,
        id: Option<Uuid>,
    ) -> Result<Vec<RestorePointRow>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let rows = sqlx::query(
            "select id, label, reason::text, at, wal_lsn::text, actor_kind, actor, on_behalf_of
            from database_restore_points where tenant_id=$1 and node_id=$2 and dropped_at is null
            and ($3::timestamptz is null or (at,id)<($3,$4)) and ($6::uuid is null or id=$6)
            order by at desc, id desc limit $5",
        )
        .bind(tenant)
        .bind(node)
        .bind(after.map(|p| p.0))
        .bind(after.map(|p| p.1))
        .bind(limit)
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        rows.iter()
            .map(|r| {
                Ok(RestorePointRow {
                    id: r.try_get("id")?,
                    tenant_id: tenant,
                    node_id: node,
                    label: r.try_get("label")?,
                    reason: r.try_get("reason")?,
                    at: r.try_get("at")?,
                    wal_lsn: r.try_get("wal_lsn")?,
                    actor: Actor {
                        actor: PrincipalRef {
                            kind: r.try_get("actor_kind")?,
                            id: r.try_get::<Uuid, _>("actor")?.into(),
                        },
                        on_behalf_of: r.try_get::<Option<Uuid>, _>("on_behalf_of")?.map(UserId),
                    },
                })
            })
            .collect()
    }

    async fn count_points(&self, tenant: TenantId, node: NodeId, reason: &str) -> Result<i64> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let n = sqlx::query_scalar(
            "select count(*) from database_restore_points
            where tenant_id=$1 and node_id=$2 and reason::text=$3 and dropped_at is null",
        )
        .bind(tenant)
        .bind(node)
        .bind(reason)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(n)
    }

    async fn branch_ready_time(
        &self,
        tenant: TenantId,
        node: NodeId,
    ) -> Result<Option<OffsetDateTime>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let at = sqlx::query_scalar(
            "select first_ready_at from databases where tenant_id=$1 and node_id=$2",
        )
        .bind(tenant)
        .bind(node)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(at)
    }

    async fn record_restore(
        &self,
        ctx: &Context,
        job: &RestoreJob,
        outcome: Option<bool>,
    ) -> Result<JournalEntry> {
        pg_record_restore(&self.pool, ctx, job, outcome, false).await
    }

    async fn record_worker_outcome(
        &self,
        ctx: &Context,
        job: &RestoreJob,
        ok: bool,
    ) -> Result<JournalEntry> {
        pg_record_restore(&self.pool, ctx, job, Some(ok), true).await
    }

    async fn claim_recovery(&self, tenant: TenantId, source: NodeId, id: Uuid) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let claimed = sqlx::query(
            "update database_restores set recovery_claimed_at=now()
            where tenant_id=$1 and node_id=$2 and id=$3 and finished_at is null",
        )
        .bind(tenant)
        .bind(source)
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        tx.commit().await?;
        Ok(claimed)
    }

    async fn protected_point(&self, tenant: TenantId, node: NodeId) -> Result<Option<Uuid>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let row: Option<Option<Uuid>> = sqlx::query_scalar(
            "select before_point_id from database_restores
            where tenant_id=$1 and node_id=$2 order by created_at desc,id desc limit 1",
        )
        .bind(tenant)
        .bind(node)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(row.flatten())
    }

    async fn snapshot_databases(&self) -> Result<Vec<(TenantId, NodeId)>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("select set_config('ruum.system','on',true)")
            .execute(&mut *tx)
            .await?;
        let rows =
            sqlx::query_as("select tenant_id,node_id from databases order by tenant_id,node_id")
                .fetch_all(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok(rows)
    }

    async fn forget_point(&self, tenant: TenantId, node: NodeId, id: Uuid) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // The kept classes go with the snapshot: they name the people who confirmed them.
        sqlx::query("update database_restore_points set dropped_at=now(), column_classes=null where tenant_id=$1 and node_id=$2 and id=$3 and dropped_at is null")
            .bind(tenant).bind(node).bind(id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn unfinished_restores(&self) -> Result<Vec<(TenantId, NodeId, Uuid)>> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("select set_config('ruum.system','on',true)")
            .execute(&mut *tx)
            .await?;
        let ids = sqlx::query_as(
            "select tenant_id,node_id,id from database_restores where finished_at is null",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(ids)
    }

    async fn unfinished_restore(
        &self,
        tenant: TenantId,
        source: NodeId,
        id: Uuid,
    ) -> Result<Option<RestoreJob>> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        // The person behind the restore: the actor, or the user an agent acted for (a failed
        // publish of an agent restores too, card W-3a-m).
        let row = sqlx::query("select target_node_id,restore_to,restore_point_id,before_point_id,coalesce(on_behalf_of,actor) as actor from database_restores
            where tenant_id=$1 and node_id=$2 and id=$3 and finished_at is null")
            .bind(tenant).bind(source).bind(id).fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        row.map(|r| {
            Ok(RestoreJob {
                id,
                tenant,
                source,
                target: r.try_get("target_node_id")?,
                at: r.try_get("restore_to")?,
                point: r.try_get("restore_point_id")?,
                before: r.try_get("before_point_id")?,
                user: r.try_get("actor")?,
                publish: None,
            })
        })
        .transpose()
    }

    async fn set_preparing(&self, tenant: TenantId, node: NodeId, preparing: bool) -> Result<()> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        sqlx::query("update databases set restore_preparing=$3 where tenant_id=$1 and node_id=$2 and restore_preparing<>$3")
            .bind(tenant).bind(node).bind(preparing).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn restoring(&self, tenant: TenantId, target: NodeId) -> Result<bool> {
        let mut tx = begin_tenant(&self.pool, tenant).await?;
        let running = sqlx::query_scalar("select exists(select 1 from database_restores where tenant_id=$1 and target_node_id=$2 and finished_at is null) or exists(select 1 from databases where tenant_id=$1 and node_id=$2 and restore_preparing)")
            .bind(tenant).bind(target).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok(running)
    }
}

/// After an in-place restore of `node` to `point`, the `applied` rows are the ones that were
/// applied at the point (card MAIL-1, DATABASES-5), in the transaction of the outcome:
///
/// - a migration that ran after the point is `rolled_back`, so a publish runs it again;
/// - a migration of the point that an earlier restore rolled back is `applied` again (a restore
///   forward, to the safety point).
///
/// The rows go out before the others come back: one name has one applied row at most
/// (`database_migrations_applied_key`). A point that does not know its migrations changes
/// nothing.
async fn pg_history_follows(
    conn: &mut sqlx::PgConnection,
    tenant: TenantId,
    node: NodeId,
    point: Uuid,
) -> Result<()> {
    let Some(applied) = pg_point_facts(conn, tenant, node, point).await?.applied else {
        return Ok(());
    };
    for sql in [
        "update database_migrations set status = 'rolled_back' where tenant_id = $1 \
         and node_id = $2 and status = 'applied' and not (id = any($3))",
        "update database_migrations set status = 'applied' where tenant_id = $1 \
         and node_id = $2 and status = 'rolled_back' and id = any($3)",
    ] {
        sqlx::query(sql)
            .bind(tenant)
            .bind(node)
            .bind(&applied)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// `record_restore` on Postgres; `worker`: refused once a recovery claimed the job.
async fn pg_record_restore(
    pool: &sqlx::PgPool,
    ctx: &Context,
    job: &RestoreJob,
    outcome: Option<bool>,
    worker: bool,
) -> Result<JournalEntry> {
    let mut tx = crate::sharing::postgres::begin(pool, ctx).await?;
    if let Some(ok) = outcome {
        let updated = sqlx::query(
            "update database_restores set finished_at=now(), state=$4::provider_state, error=$5
            where tenant_id=$1 and node_id=$2 and id=$3 and finished_at is null
            and (not $6 or recovery_claimed_at is null)",
        )
        .bind(ctx.tenant)
        .bind(job.source)
        .bind(job.id)
        .bind(if ok { "ready" } else { "failed" })
        .bind((!ok).then_some("restore_failed"))
        .bind(worker)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(Error::not_found("running restore"));
        }
        // A failed publish's restore (card W-3a-m): the rows of the migrations it undid become
        // `rolled_back` in the transaction of the outcome, so the history never says `applied`
        // for a schema that the restore removed (and never `rolled_back` for one it kept). A
        // `failed` row in the list is a run with an open outcome, undone by the restore too.
        let ids = job.rolled_back_migrations();
        if ok && !ids.is_empty() {
            sqlx::query(
                "update database_migrations set status = 'rolled_back' \
                 where tenant_id = $1 and node_id = $2 and id = any($3) \
                 and status in ('applied', 'failed')",
            )
            .bind(ctx.tenant)
            .bind(job.source)
            .bind(ids)
            .execute(&mut *tx)
            .await?;
        }
        if ok && job.source == job.target {
            pg_history_follows(&mut tx, ctx.tenant, job.source, job.point).await?;
        }
    } else {
        if job.source == job.target {
            sqlx::query(
                "update databases set restore_preparing=false where tenant_id=$1 and node_id=$2",
            )
            .bind(ctx.tenant)
            .bind(job.source)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("insert into database_restores(id,tenant_id,node_id,target_node_id,in_place,restore_to,
                restore_point_id,before_point_id,actor_kind,actor,on_behalf_of) values($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
                .bind(job.id).bind(ctx.tenant).bind(job.source).bind(job.target).bind(job.source == job.target)
                .bind(job.at).bind(job.point).bind(job.before).bind(ctx.actor.actor.kind).bind(ctx.actor.actor.id.0)
                .bind(ctx.actor.on_behalf_of.map(|u| u.0)).execute(&mut *tx).await?;
    }
    let revision =
        sqlx::query_scalar("select revision from nodes where tenant_id=$1 and id=$2 for share")
            .bind(ctx.tenant)
            .bind(job.source)
            .fetch_one(&mut *tx)
            .await?;
    let event =
        crate::journal::postgres::append(&mut tx, ctx, job.entry(outcome, revision)).await?;
    tx.commit().await?;
    Ok(event)
}
