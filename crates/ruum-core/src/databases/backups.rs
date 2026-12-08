//! Named and automatic snapshot restore points (D-4). A restore holds the
//! database migration lock until its worker has recorded the outcome.

use super::access::grants::RestorePointRow;
use super::*;
use crate::actor::{Actor, require_user_actor};
use crate::ids::UserId;
use crate::providers::invalid;
use ruum_dbengine::{EngineError, NewDatabase, RestorePointMark};
use serde_json::json;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

mod store;
pub use store::BackupStore;

#[derive(Debug, Deserialize)]
pub struct CreatePoint {
    pub label: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    #[default]
    NewNode,
    InPlace,
}

#[derive(Debug, Deserialize)]
pub struct RestoreRequest {
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub at: Option<OffsetDateTime>,
    pub restore_point_id: Option<Uuid>,
    #[serde(default)]
    pub target: Target,
    pub name: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RestorePoint {
    pub id: Uuid,
    pub node_id: NodeId,
    pub label: Option<String>,
    pub reason: String,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub by: Actor,
}

impl From<RestorePointRow> for RestorePoint {
    fn from(p: RestorePointRow) -> Self {
        Self {
            id: p.id,
            node_id: p.node_id,
            label: p.label,
            reason: p.reason,
            at: p.at,
            by: p.actor,
        }
    }
}

#[derive(Clone, Debug)]
pub struct RestoreJob {
    id: Uuid,
    tenant: TenantId,
    source: NodeId,
    target: NodeId,
    at: OffsetDateTime,
    point: Uuid,
    before: Option<Uuid>,
    user: UserId,
}

impl RestoreJob {
    pub(super) fn references(&self, tenant: TenantId, node: NodeId) -> bool {
        self.tenant == tenant && (self.source == node || self.target == node)
    }

    fn entry(&self, outcome: Option<bool>, revision: i64) -> NewEntry {
        let target = if self.source == self.target {
            Target::InPlace
        } else {
            Target::NewNode
        };
        let mut data =
            json!({ "restore_id": self.id, "target": target, "target_node_id": self.target });
        let event = match outcome {
            None => {
                data["to"] = json!(self.at.format(&Rfc3339).expect("database timestamp"));
                data["restore_point_id"] = json!(self.point);
                data["safety_restore_point_id"] = json!(self.before);
                EventType::DatabaseRestoreStarted
            }
            Some(true) => EventType::DatabaseRestored,
            Some(false) => {
                data["reason"] = json!("restore_failed");
                EventType::DatabaseRestoreFailed
            }
        };
        NewEntry {
            event,
            node_id: Some(self.source),
            revision: Some(revision),
            data,
        }
    }
}

fn unsupported() -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::Conflict,
            "this database engine cannot make restore points",
        )
        .with_hint("restore_points_not_supported"),
    )
}

pub(super) fn snapshot_error(e: EngineError) -> Error {
    match e {
        EngineError::RestorePointLimit(cap) => Error::Api(ApiError::new(ErrorCode::Conflict, "the database has reached its restore point limit")
            .with_hint(format!("The limit is {cap} live restore points per database. Try again after older points expire."))),
        EngineError::NotReady => query::not_ready_error().into(),
        EngineError::Unsupported(_) => unsupported(),
        EngineError::RestorePointNotFound => Error::not_found("restore point"),
        other => {
            // The engine text stays in the log (decision 0004-8).
            tracing::warn!(error = %other, "a snapshot operation failed");
            Error::api(
                ErrorCode::Unavailable,
                "the snapshot operation failed; try again",
            )
        }
    }
}

fn mark(p: &RestorePointRow) -> RestorePointMark {
    RestorePointMark {
        at: p.at,
        wal_lsn: p.wal_lsn.clone(),
    }
}

impl DatabaseService {
    async fn backup_engine(
        &self,
        tenant: TenantId,
        typed: &TypedNodeRow,
    ) -> Result<Arc<dyn DatabaseEngine>> {
        let manifest = self
            .deps
            .store
            .manifest(tenant, typed.desired_version)
            .await?
            .ok_or_else(|| Error::not_found("database manifest"))?;
        let kind = manifest::EngineSpec::of(&manifest)?.engine;
        self.deps
            .engines
            .get(kind)
            .filter(|e| e.supports_restore_points())
            .cloned()
            .ok_or_else(unsupported)
    }

    pub async fn list_restore_points(
        &self,
        ctx: &Context,
        id: NodeId,
        page: PageRequest,
    ) -> Result<Page<RestorePoint>> {
        refuse_share_link(ctx)?;
        self.database_node(ctx, id).await?;
        let typed = self.typed_row(ctx.tenant, id).await?;
        self.backup_engine(ctx.tenant, &typed).await?;
        let after = page
            .cursor
            .as_ref()
            .map(|c| migrations::decode_page_cursor("rp1", id, c))
            .transpose()?;
        let limit = page.limit() as usize;
        let mut rows = self
            .deps
            .store
            .points(ctx.tenant, id, after, limit as i64 + 1, None)
            .await?;
        let next_cursor = if rows.len() > limit {
            rows.truncate(limit);
            rows.last()
                .map(|p| migrations::page_cursor("rp1", id, p.at, p.id))
        } else {
            None
        };
        Ok(Page {
            items: rows.into_iter().map(Into::into).collect(),
            next_cursor,
        })
    }

    async fn point_at_head(
        &self,
        ctx: &Context,
        row: &DatabaseRow,
        engine: &dyn DatabaseEngine,
        reason: &str,
        label: Option<&str>,
    ) -> Result<RestorePoint> {
        let db = row.database_ref();
        let mark = engine
            .create_restore_point(&db)
            .await
            .map_err(snapshot_error)?;
        // A metadata commit can succeed even if its acknowledgement is lost. Leave
        // the mark intact on error. The sweep reclaims any unreferenced snapshot.
        let id = self
            .deps
            .store
            .save_point(ctx, row.node_id, reason, label, &mark)
            .await?;
        Ok(RestorePoint {
            id,
            node_id: row.node_id,
            label: label.map(str::to_owned),
            reason: reason.into(),
            at: mark.at,
            by: ctx.actor,
        })
    }

    async fn snapshot_source(
        &self,
        tenant: TenantId,
        id: NodeId,
    ) -> Result<(DatabaseRow, Arc<dyn DatabaseEngine>)> {
        let typed = self.typed_row(tenant, id).await?;
        let engine = self.backup_engine(tenant, &typed).await?;
        if DatabaseStatus::of(&typed, false).state != ProviderState::Ready {
            return Err(query::not_ready_error().into());
        }
        let row = self
            .deps
            .store
            .get(tenant, id)
            .await?
            .ok_or_else(|| Error::Api(query::not_ready_error()))?;
        Ok((row, engine))
    }

    async fn lock_snapshot_source(
        &self,
        tenant: TenantId,
        id: NodeId,
    ) -> Result<migrations::MigrationLock> {
        let store = &self.deps.store;
        if store.restoring(tenant, id).await? {
            return Err(query::not_ready_error().into());
        }
        match store
            .lock_migrations(tenant, id, migrations::LOCK_WAIT)
            .await
        {
            Ok(lock) => Ok(lock),
            Err(error) => {
                if store.restoring(tenant, id).await? {
                    return Err(query::not_ready_error().into());
                }
                Err(error)
            }
        }
    }

    pub async fn create_restore_point(
        &self,
        ctx: &Context,
        id: NodeId,
        req: CreatePoint,
    ) -> Result<Written<RestorePoint>> {
        refuse_share_link(ctx)?;
        let node = self.database_node(ctx, id).await?;
        authz::require(&*self.deps.authz, &*self.deps.nodes, ctx, id, Role::Edit).await?;
        if node.trashed_at.is_some() {
            return Err(in_trash());
        }
        if !(1..=200).contains(&req.label.chars().count()) || req.label.contains('\0') {
            return Err(invalid(
                "the label must have 1 to 200 characters and no NUL",
                "/label",
            ));
        }
        let _lock = self.lock_snapshot_source(ctx.tenant, id).await?;
        let (row, engine) = self.snapshot_source(ctx.tenant, id).await?;
        let point = self
            .point_at_head(ctx, &row, &*engine, "manual", Some(&req.label))
            .await?;
        Ok(Written {
            change: ChangeInfo {
                seq: None,
                at: point.at,
                actor: ctx.actor,
            },
            value: point,
        })
    }

    async fn prepare_in_place(
        &self,
        ctx: &Context,
        row: &DatabaseRow,
        engine: &dyn DatabaseEngine,
    ) -> Result<Uuid> {
        self.deps
            .store
            .set_preparing(ctx.tenant, row.node_id, true)
            .await?;
        match self
            .point_at_head(ctx, row, engine, "before_restore", None)
            .await
        {
            Ok(point) => Ok(point.id),
            Err(e) => {
                self.deps
                    .store
                    .set_preparing(ctx.tenant, row.node_id, false)
                    .await?;
                Err(e)
            }
        }
    }

    pub async fn restore_database(
        &self,
        ctx: &Context,
        id: NodeId,
        req: RestoreRequest,
        public_url: &str,
    ) -> Result<Written<Database>> {
        let user = require_user_actor(ctx).map_err(|_| {
            Error::Api(
                ApiError::new(
                    ErrorCode::UserRequired,
                    "a person must restore the database",
                )
                .with_hint(format!(
                    "{}/t/{}/databases/{id}/backups",
                    public_url.trim_end_matches('/'),
                    ctx.tenant
                )),
            )
        })?;
        let d = &self.deps;
        let source = self.database_node(ctx, id).await?;
        authz::require(&*d.authz, &*d.nodes, ctx, id, Role::Manage).await?;
        if source.trashed_at.is_some() {
            return Err(in_trash());
        }
        if req.at.is_some() {
            return Err(invalid(
                "point-in-time restore is not available yet; choose a restore point",
                "point_in_time_not_available",
            ));
        }
        if req.target == Target::NewNode {
            self.check_guest_policy(ctx).await?;
        }
        let lock = self.lock_snapshot_source(ctx.tenant, id).await?;
        let (row, engine) = self.snapshot_source(ctx.tenant, id).await?;
        let point_id = req
            .restore_point_id
            .ok_or_else(|| invalid("choose a restore point", "/restore_point_id"))?;
        let p = d
            .store
            .points(ctx.tenant, id, None, 1, Some(point_id))
            .await?
            .pop()
            .ok_or_else(|| Error::not_found("restore point"))?;
        if row.branch_of.is_some()
            && d.store
                .branch_ready_time(ctx.tenant, id)
                .await?
                .is_none_or(|ready| p.at < ready)
        {
            return Err(invalid(
                "the point precedes the ready time of this branch",
                "/restore_point_id",
            ));
        }
        let key = d
            .queries
            .keys
            .engine_key(ctx.tenant, row.key_node_id)
            .await?;
        let (target, before) = match req.target {
            Target::InPlace => (
                source,
                Some(self.prepare_in_place(ctx, &row, &*engine).await?),
            ),
            Target::NewNode => {
                self.check_plan(ctx.tenant, row.engine).await?;
                let typed = self.typed_row(ctx.tenant, id).await?;
                let manifest = d
                    .store
                    .manifest(ctx.tenant, typed.desired_version)
                    .await?
                    .ok_or_else(|| Error::not_found("database manifest"))?;
                // This source reference also prevents a lost create from becoming an empty database.
                let manifest = branches::branch_manifest(&manifest, id, typed.desired_version);
                let choose_name = req.name.is_none();
                let name = req.name.unwrap_or_else(|| {
                    let suffix = format!(
                        " (restored {})",
                        p.at.format(&Rfc3339).expect("database timestamp")
                    );
                    let room = crate::nodes::MAX_NAME_CHARS.saturating_sub(suffix.chars().count());
                    format!(
                        "{}{suffix}",
                        source
                            .name
                            .chars()
                            .take(room)
                            .collect::<String>()
                            .trim_end()
                    )
                });
                let new = NewTyped {
                    parent_id: source.parent_id.ok_or_else(|| Error::not_found("parent"))?,
                    name,
                    node_type: NODE_TYPE.into(),
                    provider: PROVIDER_ID.into(),
                    manifest: manifest.clone(),
                    on_conflict: if choose_name {
                        OnConflict::Rename
                    } else {
                        OnConflict::Fail
                    },
                };
                let parent = d.nodes.get(ctx, new.parent_id).await?;
                let result = if parent.kind == NodeKind::Typed {
                    d.nodes.create_typed_child(ctx, new).await?
                } else {
                    d.nodes.create_typed(ctx, new).await?
                };
                let version = result
                    .value
                    .head_version
                    .ok_or_else(|| Error::Internal("the restored node has no version".into()))?;
                d.store.created(&result.value, version, &manifest);
                (result.value, None)
            }
        };
        let job = RestoreJob {
            id: Uuid::now_v7(),
            tenant: ctx.tenant,
            source: id,
            target: target.id,
            at: p.at,
            point: p.id,
            before,
            user,
        };
        let entry = match d.store.record_restore(ctx, &job, None).await {
            Ok(entry) => entry,
            Err(e) => {
                if before.is_some() {
                    d.store.set_preparing(ctx.tenant, id, false).await?;
                } else {
                    d.provider
                        .restore_status(ctx.tenant, target.id, false)
                        .await?;
                }
                return Err(e);
            }
        };
        // The job now gates all reads of the target on every replica. Build the response
        // before starting the worker so even a fast restore answers with the running status.
        let answer = self.view(ctx, target).await;
        let svc = self.clone();
        let ctx = ctx.clone();
        tokio::spawn(async move {
            let _lock = lock;
            let result = svc
                .install_snapshot(&ctx, &job, &row, &*engine, &mark(&p), &key)
                .await;
            if svc
                .finish_restore(&ctx, &job, result.is_ok())
                .await
                .is_err()
            {
                tracing::warn!(restore = %job.id, "the restore sweeper must settle this job");
            }
        });
        Ok(Written {
            value: answer?,
            change: ChangeInfo {
                seq: Some(entry.seq),
                actor: entry.actor,
                at: entry.at,
            },
        })
    }

    async fn install_snapshot(
        &self,
        ctx: &Context,
        job: &RestoreJob,
        row: &DatabaseRow,
        engine: &dyn DatabaseEngine,
        mark: &RestorePointMark,
        key: &ruum_dbengine::PseudonymKey,
    ) -> Result<()> {
        let db = row.database_ref();
        let target = if job.source == job.target {
            engine
                .restore_in_place(&db, mark, key)
                .await
                .map_err(snapshot_error)?;
            db
        } else {
            let new = NewDatabase {
                tenant_id: ctx.tenant.0,
                node_id: job.target.0,
                engine_version: row.engine_version.clone(),
                extensions: row.extensions.clone(),
            };
            let made = engine
                .restore_into_new(&db, mark, &new, key)
                .await
                .map_err(snapshot_error)?;
            let target = DatabaseRow {
                node_id: job.target,
                cluster: made.database.cluster.clone(),
                engine_name: made.database.engine_name.clone(),
                branch_of: None,
                branch_data: None,
                key_node_id: row.key_node_id,
                ..row.clone()
            };
            if let Err(e) = self.deps.store.insert(&target, &made.roles).await {
                engine
                    .drop_database(&made.database)
                    .await
                    .map_err(snapshot_error)?;
                return Err(e);
            }
            made.database
        };
        let sync =
            crate::privacy::postgres::strict_sync(self, ctx.tenant, job.target, row.engine).await?;
        engine
            .sync_lens(&target, key, &sync)
            .await
            .map_err(snapshot_error)?;
        Ok(())
    }

    async fn finish_restore(&self, ctx: &Context, job: &RestoreJob, ok: bool) -> Result<()> {
        // An interrupted swap might already have replaced the live database. Put
        // its safety snapshot back before reporting that the failed job is over.
        let serving = if ok {
            true
        } else if job.before.is_some() {
            match self.undo_failed_restore(ctx, job).await {
                Ok(()) => true,
                // The database could not be reached yet (review D-4): leave the job
                // unfinished, so queries stay refused and the sweeper tries again.
                Err(e) if e.to_api().code == ErrorCode::DatabaseNotReady => return Err(e),
                Err(_) => false,
            }
        } else {
            false
        };
        self.deps
            .provider
            .restore_status(ctx.tenant, job.target, serving)
            .await?;
        self.deps.store.record_restore(ctx, job, Some(ok)).await?;
        Ok(())
    }

    async fn undo_failed_restore(&self, ctx: &Context, job: &RestoreJob) -> Result<()> {
        let d = &self.deps;
        let before = job.before.ok_or_else(|| Error::not_found("safety point"))?;
        let point = d
            .store
            .points(ctx.tenant, job.source, None, 1, Some(before))
            .await?
            .pop()
            .ok_or_else(|| Error::not_found("safety point"))?;
        let row = d
            .store
            .get(ctx.tenant, job.source)
            .await?
            .ok_or_else(|| Error::not_found("database"))?;
        let engine = d
            .engines
            .get(row.engine)
            .ok_or_else(|| engine_not_available(row.engine))?;
        let key = d
            .queries
            .keys
            .engine_key(ctx.tenant, row.key_node_id)
            .await?;
        // A process that stopped inside the swap left the database closed to connections.
        // Any failure here keeps the job unfinished (not ready), so the sweeper tries again.
        engine
            .reopen_after_interrupted_restore(&row.database_ref())
            .await
            .map_err(|e| {
                tracing::warn!(restore = %job.id, error = %e, "the database could not be opened for the rollback");
                Error::Api(query::not_ready_error())
            })?;
        self.install_snapshot(ctx, job, &row, &**engine, &mark(&point), &key)
            .await
    }

    pub async fn sweep_restore_points(&self, now: OffsetDateTime) -> Result<usize> {
        let cutoff = now - time::Duration::days(7);
        let store = &self.deps.store;
        let mut removed = 0;
        for (tenant, node) in store.snapshot_databases().await? {
            let Ok(_lock) = store
                .lock_migrations(tenant, node, migrations::SWEEP_LOCK_WAIT)
                .await
            else {
                continue;
            };
            match self.sweep_database(tenant, node, cutoff).await {
                Ok(n) => removed += n,
                Err(_) => tracing::warn!(%tenant, %node, "snapshot cleanup will be retried"),
            }
        }
        Ok(removed)
    }

    async fn sweep_database(
        &self,
        tenant: TenantId,
        node: NodeId,
        cutoff: OffsetDateTime,
    ) -> Result<usize> {
        let store = &self.deps.store;
        let Some(row) = store.get(tenant, node).await? else {
            return Ok(0);
        };
        let Some(engine) = self.deps.engines.get(row.engine) else {
            return Ok(0);
        };
        let db = row.database_ref();
        // The source lock proves no worker still owns an unfinished preparation. A process
        // that stopped inside the drain of the safety snapshot left the database closed:
        // open it again before the flag goes, so queries stay refused until it serves.
        if store.restoring(tenant, node).await? {
            engine
                .reopen_after_interrupted_restore(&db)
                .await
                .map_err(snapshot_error)?;
            store.set_preparing(tenant, node, false).await?;
        }
        let physical = match engine.restore_point_marks(&db).await {
            Ok(marks) => marks,
            // The same for the drain of any other snapshot (a grant's, a migration's).
            Err(_) => {
                engine
                    .reopen_after_interrupted_restore(&db)
                    .await
                    .map_err(snapshot_error)?;
                engine
                    .restore_point_marks(&db)
                    .await
                    .map_err(snapshot_error)?
            }
        };
        let protected = store.protected_point(tenant, node).await?;
        let mut orphans: HashMap<_, _> = physical
            .into_iter()
            .filter(|m| m.at < cutoff)
            .map(|m| (m.at, m))
            .collect();
        let mut after = Some((cutoff, Uuid::nil()));
        let mut removed = 0;
        loop {
            let rows = store.points(tenant, node, after, 100, None).await?;
            let Some(last) = rows.last() else { break };
            after = Some((last.at, last.id));
            for p in rows {
                let m = mark(&p);
                orphans.remove(&m.at);
                if Some(p.id) != protected {
                    engine
                        .drop_restore_point(&db, &m)
                        .await
                        .map_err(snapshot_error)?;
                    store.forget_point(tenant, node, p.id).await?;
                    removed += 1;
                }
            }
        }
        // An interrupted cross-database write can leave a snapshot without a grant,
        // migration or restore-point row. Age it out under the same retention rule.
        for m in orphans.into_values() {
            engine
                .drop_restore_point(&db, &m)
                .await
                .map_err(snapshot_error)?;
            removed += 1;
        }
        Ok(removed)
    }
}

pub async fn run_sweeper(svc: Arc<DatabaseService>) {
    loop {
        if let Ok(jobs) = svc.deps.store.unfinished_restores().await {
            for (tenant, source, id) in jobs {
                // A live worker owns this lock. Recheck after acquiring it.
                let Ok(_lock) = svc
                    .deps
                    .store
                    .lock_migrations(tenant, source, migrations::SWEEP_LOCK_WAIT)
                    .await
                else {
                    continue;
                };
                if let Ok(Some(job)) = svc.deps.store.unfinished_restore(tenant, source, id).await {
                    let ctx = Context {
                        tenant,
                        actor: Actor::user(job.user),
                        scope: None,
                        idempotency_key: None,
                    };
                    if svc.finish_restore(&ctx, &job, false).await.is_err() {
                        tracing::warn!(%tenant, %source, restore=%id, "restore recovery will be retried");
                    }
                }
            }
        }
        if svc.sweep_restore_points(crate::now()).await.is_err() {
            tracing::warn!("restore point sweep will be retried");
        }
        tokio::time::sleep(std::time::Duration::from_secs(300)).await;
    }
}

#[cfg(test)]
mod tests;
