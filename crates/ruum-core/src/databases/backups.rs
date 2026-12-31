//! Named and automatic snapshot restore points (D-4). A restore holds the
//! database migration lock until its worker has recorded the outcome.

use super::access::grants::RestorePointRow;
use super::*;
use crate::actor::{Actor, require_user_actor};
use crate::ids::UserId;
use crate::providers::invalid;
use ruum_dbengine::{
    Catalog, CatalogSync, EngineError, EngineKind, LensSpec, NewDatabase, RestoreFailure,
    RestorePointMark,
};
use serde_json::json;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

mod store;
pub use store::{BackupStore, PointFacts};
pub(in crate::databases) use store::{pg_keep_point_facts, pg_point_facts};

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
    /// Set when a failed publish restores a live database (card W-3a-m,
    /// [`DatabaseService::restore_after_failed_publish`]): the journal names the publish, and the
    /// worker's `ok` outcome marks these migration rows `rolled_back` in the same transaction.
    publish: Option<PublishRestoreOf>,
}

/// The publish behind a [`RestoreJob`] (card W-3a-m).
#[derive(Clone, Debug)]
pub struct PublishRestoreOf {
    pub app_id: NodeId,
    pub deployment_id: Uuid,
    /// The migration rows of the publish that the restore undoes.
    pub migration_ids: Vec<Uuid>,
}

#[cfg(test)]
impl RestoreJob {
    /// The in-place job of a failed publish's restore of `node` to `point` (store tests).
    pub(crate) fn publish_test(
        tenant: TenantId,
        node: NodeId,
        point: Uuid,
        user: UserId,
        migration_ids: Vec<Uuid>,
    ) -> Self {
        Self {
            id: Uuid::now_v7(),
            tenant,
            source: node,
            target: node,
            at: crate::now(),
            point,
            before: Some(point),
            user,
            publish: Some(PublishRestoreOf {
                app_id: node,
                deployment_id: Uuid::now_v7(),
                migration_ids,
            }),
        }
    }
}

impl RestoreJob {
    /// The migration rows that an `ok` outcome of this job marks `rolled_back`.
    pub(super) fn rolled_back_migrations(&self) -> &[Uuid] {
        self.publish
            .as_ref()
            .map(|p| p.migration_ids.as_slice())
            .unwrap_or_default()
    }

    pub(super) fn references(&self, tenant: TenantId, node: NodeId) -> bool {
        self.tenant == tenant && (self.source == node || self.target == node)
    }

    /// Completed in-place restores that can change the schema seen by an app rollback.
    pub(super) fn schema_barrier(
        &self,
        tenant: TenantId,
        node: NodeId,
        outcome: Option<bool>,
    ) -> Option<Uuid> {
        (self.tenant == tenant
            && self.source == node
            && self.target == node
            && outcome.is_some()
            && (self.publish.is_none() || outcome == Some(false)))
        .then_some(self.id)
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
                if let Some(p) = &self.publish {
                    data["trigger"] = json!("publish_failed");
                    data["app_id"] = json!(p.app_id);
                    data["deployment_id"] = json!(p.deployment_id);
                    data["migration_ids"] = json!(p.migration_ids);
                }
                EventType::DatabaseRestoreStarted
            }
            Some(true) => {
                if let Some(p) = &self.publish {
                    data["migration_ids"] = json!(p.migration_ids);
                }
                EventType::DatabaseRestored
            }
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

/// The manual points of one database may fill a quarter of the restore point cap (review D-4,
/// 2): the rest stays free for the automatic safety points (write grants, migrations on live
/// data, restores). Provisional, like the cap: the person confirms it.
/// Below a cap of 4 no named point is allowed (review D-4 re-check, new defect 2).
pub fn manual_point_cap() -> usize {
    ruum_dbengine::restore_point_cap() / 4
}

/// The migration lock of a restore as the engine's fence ([`ruum_dbengine::Fence`]).
struct LockFence<'a>(tokio::sync::Mutex<&'a mut migrations::MigrationLock>);

#[async_trait]
impl ruum_dbengine::Fence for LockFence<'_> {
    async fn holds(&self) -> bool {
        self.0.lock().await.held().await
    }
}

/// How a restore worker ended.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Outcome {
    Restored,
    /// Failed before the target changed: no rollback is due.
    FailedUnchanged,
    /// Failed, and the target may hold restored data (or nobody knows: a recovery).
    FailedMaybeChanged,
}

/// How [`DatabaseService::run_restore`] left its job.
#[derive(Clone, Copy, Debug, PartialEq)]
enum RestoreEnd {
    /// The job recorded this outcome.
    Settled(Outcome),
    /// The job stays open (reads refused) until the sweeper settles it.
    Unsettled,
}

/// What [`DatabaseService::restore_after_failed_publish`] did to one live database (card
/// W-3a-m).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PublishRestore {
    /// Restored to the publish's restore point; the publish's migration rows are
    /// `rolled_back`; writes after that point are in the safety point.
    Restored {
        restore_id: Uuid,
        safety_restore_point_id: Uuid,
    },
    /// Not restored, nothing changed: the database keeps the publish's migrations, their rows
    /// stay `applied`. `reason` is a machine-readable word.
    Kept { reason: &'static str },
    /// The restore failed and was settled: the database is as it was right before it (with
    /// the publish's migrations, rows `applied`).
    Failed {
        restore_id: Uuid,
        safety_restore_point_id: Uuid,
    },
    /// The restore could not be settled now: reads wait until the sweeper puts the safety
    /// snapshot back (the database then keeps the publish's migrations, rows `applied`).
    Recovering {
        restore_id: Uuid,
        safety_restore_point_id: Uuid,
    },
}

impl PublishRestore {
    /// The `details` entry of a publish error for database `node` (card W-3a-m): `outcome`
    /// (`restored`, `kept`, `restore_failed`, `recovering`), the restore and the safety point.
    pub fn details(&self, node: NodeId) -> serde_json::Value {
        match self {
            Self::Restored {
                restore_id,
                safety_restore_point_id,
            } => json!({
                "database_id": node,
                "outcome": "restored",
                "restore_id": restore_id,
                "safety_restore_point_id": safety_restore_point_id,
            }),
            Self::Kept { reason } => json!({
                "database_id": node,
                "outcome": "kept",
                "reason": reason,
            }),
            Self::Failed {
                restore_id,
                safety_restore_point_id,
            } => json!({
                "database_id": node,
                "outcome": "restore_failed",
                "restore_id": restore_id,
                "safety_restore_point_id": safety_restore_point_id,
            }),
            Self::Recovering {
                restore_id,
                safety_restore_point_id,
            } => json!({
                "database_id": node,
                "outcome": "recovering",
                "restore_id": restore_id,
                "safety_restore_point_id": safety_restore_point_id,
            }),
        }
    }

    /// Whether the publish's migrations are gone from the database (and their rows
    /// `rolled_back`).
    pub fn restored(&self) -> bool {
        matches!(self, Self::Restored { .. })
    }
}

/// A failed [`DatabaseService::install_snapshot`].
struct InstallFailure {
    error: Error,
    changed: bool,
}

impl InstallFailure {
    fn changed(error: Error) -> Self {
        Self {
            error,
            changed: true,
        }
    }
}

/// The catalog sync of a restored database (card MAIL-1, DATABASES-2): it gives the columns their
/// kept classes back before the lens is built, so no lens ever shows a secret as `personal`.
struct RestoredSync<'a> {
    svc: &'a DatabaseService,
    tenant: TenantId,
    node: NodeId,
    engine: EngineKind,
    kept: Vec<classes::kept::KeptClass>,
    restorer: UserId,
    strict: crate::privacy::postgres::StrictSync,
}

impl RestoredSync<'_> {
    async fn keep(&self, catalog: &Catalog) -> Result<()> {
        let live = classes::live_columns(catalog, classes::user_schema(self.engine));
        let manifest =
            crate::privacy::postgres::head_classes(self.svc, self.tenant, self.node).await?;
        let version = self
            .svc
            .typed_row(self.tenant, self.node)
            .await?
            .desired_version;
        let raised = self
            .svc
            .deps
            .columns
            .keep_classes(
                self.tenant,
                self.node,
                Some(&manifest),
                &live,
                &self.kept,
                self.restorer,
                version,
                crate::now(),
            )
            .await?;
        if raised.is_empty() {
            return Ok(());
        }
        tracing::info!(tenant = %self.tenant, node = %self.node, columns = raised.len(),
            "a restore kept the classes of columns");
        // The manifest says the same as the store: a `full` branch takes its lens from it. The
        // store alone is enough for this database, so a failure does not undo the restore.
        if let Err(e) = self
            .svc
            .raise_manifest_classes(self.tenant, self.node, "classes kept by a restore", &raised)
            .await
        {
            tracing::warn!(tenant = %self.tenant, node = %self.node,
                error = %crate::providers::store::error_text(&e),
                "the manifest does not have the classes that a restore kept");
        }
        Ok(())
    }
}

#[async_trait]
impl CatalogSync for RestoredSync<'_> {
    async fn sync(&self, catalog: &Catalog) -> std::result::Result<LensSpec, EngineError> {
        self.keep(catalog)
            .await
            .map_err(|e| EngineError::CatalogSync(crate::providers::store::error_text(&e)))?;
        self.strict.sync(catalog).await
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

    /// The migration lock of a ready database for the time of a snapshot and its row, so that the
    /// facts of the restore point are those of the snapshot.
    pub(in crate::databases) async fn lock_snapshot_source(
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
        let cap = manual_point_cap();
        if self
            .deps
            .store
            .count_points(ctx.tenant, id, "manual")
            .await?
            >= cap as i64
        {
            return Err(Error::Api(
                ApiError::new(
                    ErrorCode::Conflict,
                    "the database has reached its limit of named restore points",
                )
                .with_hint(format!(
                    "The limit is {cap} named restore points per database, so automatic safety \
                     points keep room. Try again after older points expire."
                )),
            ));
        }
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
        let point_id = req
            .restore_point_id
            .ok_or_else(|| invalid("choose a restore point", "/restore_point_id"))?;
        if req.target == Target::NewNode {
            self.check_guest_policy(ctx).await?;
        }
        let lock = self.lock_snapshot_source(ctx.tenant, id).await?;
        let (row, engine) = self.snapshot_source(ctx.tenant, id).await?;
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
        // Room for the copies of the restore: in place a safety point and a staging copy, else
        // the new copy until it is handed over (review D-4 re-check, new defect 1).
        let copies = if req.target == Target::InPlace { 2 } else { 1 };
        let live = engine
            .restore_point_marks(&row.database_ref())
            .await
            .map_err(snapshot_error)?
            .len();
        let cap = ruum_dbengine::restore_point_cap();
        if live + copies > cap {
            return Err(snapshot_error(EngineError::RestorePointLimit(cap)));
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
                // Held until the new node counts (the end of this arm, card PLAN-2).
                let _limits = self.check_plan(ctx.tenant, row.engine).await?;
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
            publish: None,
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
            let mut lock = lock;
            let _ = svc
                .run_restore(&ctx, &job, &row, &*engine, &mark(&p), &key, &mut lock)
                .await;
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

    /// The worker of a restore. It checks before each step that it still holds the lock of the
    /// source: a worker that lost it (its control-database session ended) stops, and the
    /// sweeper, which then holds the lock, settles the job (review D-4, Kimi finding 3).
    ///
    /// Returns how the job ended: [`RestoreEnd::Settled`] with the outcome it recorded, or
    /// [`RestoreEnd::Unsettled`] when the job stays open (reads stay refused) for the sweeper.
    #[allow(clippy::too_many_arguments)]
    async fn run_restore(
        &self,
        ctx: &Context,
        job: &RestoreJob,
        row: &DatabaseRow,
        engine: &dyn DatabaseEngine,
        mark: &RestorePointMark,
        key: &ruum_dbengine::PseudonymKey,
        lock: &mut migrations::MigrationLock,
    ) -> RestoreEnd {
        let lost = || {
            tracing::warn!(restore = %job.id, "the restore lost its lock; the sweeper settles it");
            RestoreEnd::Unsettled
        };
        if !lock.held().await {
            return lost();
        }
        let safety = match job.before {
            Some(before) => match self.safety_mark(ctx, job, before).await {
                Ok(m) => Some(m),
                Err(e) => {
                    // Nothing changed yet: the restore fails, and the database serves as it was.
                    tracing::warn!(restore = %job.id, error = %e, "the safety point could not be read");
                    if self
                        .finish_restore(ctx, job, Outcome::FailedUnchanged, lock, false)
                        .await
                        .is_err()
                    {
                        tracing::warn!(restore = %job.id, "the restore sweeper must settle this job");
                        return RestoreEnd::Unsettled;
                    }
                    return RestoreEnd::Settled(Outcome::FailedUnchanged);
                }
            },
            None => None,
        };
        let result = self
            .install_snapshot(
                ctx,
                job,
                row,
                engine,
                (job.point, mark),
                key,
                safety.as_ref(),
                lock,
            )
            .await;
        if !lock.held().await {
            return lost();
        }
        let outcome = match result {
            Ok(()) => Outcome::Restored,
            Err(f) => {
                tracing::warn!(restore = %job.id, error = %f.error, changed = f.changed, "a restore failed");
                if f.changed {
                    Outcome::FailedMaybeChanged
                } else {
                    Outcome::FailedUnchanged
                }
            }
        };
        if self
            .finish_restore(ctx, job, outcome, lock, false)
            .await
            .is_err()
        {
            tracing::warn!(restore = %job.id, "the restore sweeper must settle this job");
            return RestoreEnd::Unsettled;
        }
        RestoreEnd::Settled(outcome)
    }

    /// Restores a live database in place to `point` (the restore point that a publish took
    /// before its first migration on it) after the publish failed (card W-3a-m), as D-4's
    /// in-place restore does it, under the publish's migration `lock`:
    ///
    /// - room for the safety point and the staging copy is checked first;
    /// - a `before_restore` safety point is made at the head (D-4's `prepare_in_place`): the
    ///   live app kept writing during the publish, and the database as it is right before the
    ///   swap becomes that point's snapshot, so no write is lost;
    /// - a `database_restores` row and `database.restore_started` (with `trigger:
    ///   publish_failed`, the app, the deployment, the migration rows and the safety point) are
    ///   recorded; reads wait for the job;
    /// - D-4's worker runs here, not in a task: an interrupted swap is undone from the safety
    ///   point, and a job it cannot settle stays open for the sweeper (which puts the safety
    ///   snapshot back, so the database keeps the migrations and their rows stay `applied`);
    /// - an `ok` outcome marks `migration_ids` `rolled_back` in the transaction that records it.
    ///
    /// Never restores without the safety point: when the room check, the safety point or the
    /// job row fails, nothing is restored ([`PublishRestore::Kept`]): the database keeps the
    /// migrations of the publish and their rows stay `applied`, so the history matches the
    /// schema; the caller says so in its answer.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn restore_after_failed_publish(
        &self,
        ctx: &Context,
        row: &DatabaseRow,
        engine: &dyn DatabaseEngine,
        point: Uuid,
        point_mark: &RestorePointMark,
        publish: PublishRestoreOf,
        lock: &mut migrations::MigrationLock,
    ) -> PublishRestore {
        let d = &self.deps;
        let (tenant, node) = (ctx.tenant, row.node_id);
        let kept = |why: &'static str| {
            tracing::error!(%tenant, %node, reason = why,
                "a failed publish could not restore the live database; it keeps the publish's migrations");
            PublishRestore::Kept { reason: why }
        };
        let user = if ctx.actor.is_user() {
            UserId(ctx.actor.actor.id.0)
        } else {
            match ctx.actor.on_behalf_of {
                Some(u) => u,
                None => return kept("no_person"),
            }
        };
        let key = match d.queries.keys.engine_key(tenant, row.key_node_id).await {
            Ok(k) => k,
            Err(e) => {
                tracing::warn!(%tenant, %node, error = %crate::providers::store::error_text(&e),
                    "the key of a publish rollback could not be read");
                return kept("key_unavailable");
            }
        };
        // Room for the copies of an in-place restore: the safety point and a staging copy.
        let cap = ruum_dbengine::restore_point_cap();
        match engine.restore_point_marks(&row.database_ref()).await {
            Ok(marks) if marks.len() + 2 <= cap => {}
            Ok(_) => return kept("restore_point_limit"),
            Err(e) => {
                tracing::warn!(%tenant, %node, error = %e, "the restore points could not be counted");
                return kept("restore_points_unavailable");
            }
        }
        let before = match self.prepare_in_place(ctx, row, engine).await {
            Ok(id) => id,
            Err(e) => {
                tracing::warn!(%tenant, %node, error = %e, "the safety point of a publish rollback failed");
                return kept("safety_point_failed");
            }
        };
        let job = RestoreJob {
            id: Uuid::now_v7(),
            tenant,
            source: node,
            target: node,
            at: point_mark.at,
            point,
            before: Some(before),
            user,
            publish: Some(publish),
        };
        if let Err(e) = d.store.record_restore(ctx, &job, None).await {
            tracing::warn!(%tenant, %node, error = %e, "the restore of a failed publish was not recorded");
            if let Err(e) = d.store.set_preparing(tenant, node, false).await {
                tracing::warn!(%tenant, %node, error = %e, "the preparing flag of a publish rollback stays; the sweeper clears it");
            }
            return kept("not_recorded");
        }
        let end = self
            .run_restore(ctx, &job, row, engine, point_mark, &key, lock)
            .await;
        let (restore_id, safety_restore_point_id) = (job.id, before);
        match end {
            RestoreEnd::Settled(Outcome::Restored) => PublishRestore::Restored {
                restore_id,
                safety_restore_point_id,
            },
            RestoreEnd::Settled(_) => PublishRestore::Failed {
                restore_id,
                safety_restore_point_id,
            },
            RestoreEnd::Unsettled => PublishRestore::Recovering {
                restore_id,
                safety_restore_point_id,
            },
        }
    }

    async fn safety_mark(
        &self,
        ctx: &Context,
        job: &RestoreJob,
        before: Uuid,
    ) -> Result<RestorePointMark> {
        self.deps
            .store
            .points(ctx.tenant, job.source, None, 1, Some(before))
            .await?
            .pop()
            .map(|p| mark(&p))
            .ok_or_else(|| Error::not_found("safety point"))
    }

    /// Installs the snapshot `mark` of the restore point `point` into the target of `job`. In
    /// place, with `safety`, the database as it was right before the swap becomes the snapshot of
    /// the safety point, so no write is lost (review D-4, Kimi finding 1).
    ///
    /// The classes follow the data (card MAIL-1, DATABASES-2): the lens of the target is built
    /// with the stricter of the classes that the point kept and those of today
    /// ([`RestoredSync`]). They are read before the swap, because a catalog sync that runs right
    /// after it clears them.
    #[allow(clippy::too_many_arguments)]
    async fn install_snapshot(
        &self,
        ctx: &Context,
        job: &RestoreJob,
        row: &DatabaseRow,
        engine: &dyn DatabaseEngine,
        (point, mark): (Uuid, &RestorePointMark),
        key: &ruum_dbengine::PseudonymKey,
        safety: Option<&RestorePointMark>,
        lock: &mut migrations::MigrationLock,
    ) -> std::result::Result<(), InstallFailure> {
        let db = row.database_ref();
        let kept = self
            .classes_to_keep(ctx.tenant, job.source, point)
            .await
            .map_err(|error| InstallFailure {
                error,
                changed: false,
            })?;
        let target = if job.source == job.target {
            let restored = match safety {
                Some(safety) => {
                    let fence = LockFence(tokio::sync::Mutex::new(lock));
                    engine
                        .restore_in_place_keeping(&db, mark, key, safety, &fence)
                        .await
                }
                None => engine
                    .restore_in_place(&db, mark, key)
                    .await
                    .map_err(|error| RestoreFailure {
                        error,
                        changed: true,
                    }),
            };
            restored.map_err(|f| InstallFailure {
                error: snapshot_error(f.error),
                changed: f.changed,
            })?;
            db
        } else {
            let new = NewDatabase {
                tenant_id: ctx.tenant.0,
                node_id: job.target.0,
                engine_version: row.engine_version.clone(),
                extensions: row.extensions.clone(),
                engine_name: None,
            };
            let made = engine
                .restore_into_new(&db, mark, &new, key)
                .await
                .map_err(|e| InstallFailure::changed(snapshot_error(e)))?;
            let target = DatabaseRow {
                node_id: job.target,
                cluster: made.database.cluster.clone(),
                engine_name: made.database.engine_name.clone(),
                branch_of: None,
                branch_data: None,
                key_node_id: row.key_node_id,
                ..row.clone()
            };
            // The rows of the columns come with the `databases` row: the first sync cannot see
            // which table of the snapshot was attached later (SQL-3).
            let inserted = async {
                let catalog = engine
                    .catalog(&made.database)
                    .await
                    .map_err(snapshot_error)?;
                let live = classes::live_columns(&catalog, classes::user_schema(row.engine));
                let columns = classes::first_rows(&[], None, &live, crate::now());
                let history = CopiedHistory::At {
                    source: job.source,
                    point,
                };
                self.deps
                    .store
                    .insert_copy(&target, &made.roles, &columns, history)
                    .await
            }
            .await;
            if let Err(e) = inserted {
                engine
                    .drop_database(&made.database)
                    .await
                    .map_err(|e| InstallFailure::changed(snapshot_error(e)))?;
                return Err(InstallFailure::changed(e));
            }
            if let Err(e) = engine.mark_in_use(&made.database).await {
                tracing::warn!(tenant = %ctx.tenant, node = %job.target, error = %e, "a restored database has no mark; the hourly look sets it");
            }
            made.database
        };
        let sync = RestoredSync {
            svc: self,
            tenant: ctx.tenant,
            node: job.target,
            engine: row.engine,
            kept,
            restorer: job.user,
            strict: crate::privacy::postgres::strict_sync(self, ctx.tenant, job.target, row.engine)
                .await
                .map_err(InstallFailure::changed)?,
        };
        let lens = engine.sync_lens(&target, key, &sync).await;
        // Also when the lens failed: the kept classes can be stored by then.
        self.end_outdated_roles(ctx.tenant, job.target).await;
        lens.map_err(|e| InstallFailure::changed(snapshot_error(e)))?;
        // The views of the target are built now, whatever an earlier schema change left.
        if let Err(e) = self
            .deps
            .store
            .set_database_lens_pending(ctx.tenant, job.target, false)
            .await
        {
            tracing::warn!(tenant = %ctx.tenant, node = %job.target, error = %crate::providers::store::error_text(&e), "the mark of a rebuilt lens was not cleared; the sweeper clears it");
        }
        Ok(())
    }

    /// The classes that the data of `point` must have at least: those that the point kept, and
    /// those of `node` now (also of dropped columns, for a class that was given after the point,
    /// and for a point of an earlier release, which kept none).
    async fn classes_to_keep(
        &self,
        tenant: TenantId,
        node: NodeId,
        point: Uuid,
    ) -> Result<Vec<classes::kept::KeptClass>> {
        let facts = self.deps.store.point_facts(tenant, node, point).await?;
        let mut kept = facts.classes.unwrap_or_default();
        let today = self.deps.columns.list(tenant, node).await?;
        let manifest = crate::privacy::postgres::head_classes(self, tenant, node).await?;
        kept.extend(classes::kept::kept_classes(&today, &manifest));
        Ok(kept)
    }

    async fn finish_restore(
        &self,
        ctx: &Context,
        job: &RestoreJob,
        outcome: Outcome,
        lock: &mut migrations::MigrationLock,
        recovery: bool,
    ) -> Result<()> {
        // A recovery claims the job first; from then on the worker cannot settle it (review
        // D-4 re-check 2, Kimi finding 3). A job settled already needs nothing.
        if recovery
            && !self
                .deps
                .store
                .claim_recovery(ctx.tenant, job.source, job.id)
                .await?
        {
            return Ok(());
        }
        let serving = match outcome {
            Outcome::Restored => true,
            // A new node that did not come up never served.
            _ if job.before.is_none() => false,
            // The data is as it was, but a drain whose answer was lost may have left the
            // database closed: open it before it is reported as serving (review D-4 re-check).
            Outcome::FailedUnchanged => {
                self.reopen_source(ctx, job).await?;
                true
            }
            // An interrupted swap might already have replaced the live database. Put its
            // safety snapshot back before reporting that the failed job is over. Any failure
            // leaves the job unfinished (review D-4, Kimi finding 4): queries stay refused,
            // the database is never reported "as before" while it may not be, and the sweeper
            // tries again (runbook database.restore).
            Outcome::FailedMaybeChanged => {
                if let Err(e) = self.undo_failed_restore(ctx, job, lock).await {
                    tracing::error!(restore = %job.id, tenant = %ctx.tenant, node = %job.source, error = %e, "the rollback of a failed restore failed; it will be retried");
                    return Err(e);
                }
                true
            }
        };
        let ok = outcome == Outcome::Restored;
        if recovery {
            self.deps
                .provider
                .restore_status(ctx.tenant, job.target, serving)
                .await?;
            self.deps.store.record_restore(ctx, job, Some(ok)).await?;
            return Ok(());
        }
        // A target that does not serve (a new node that failed) gets its `failed` status before
        // the job ends: once the job is finished, nothing else would keep the reconciler from
        // taking the node's database row for a ready database (review D-4 re-check 3). A
        // recovery would report the same status.
        if !serving {
            self.deps
                .provider
                .restore_status(ctx.tenant, job.target, false)
                .await?;
            self.deps.store.record_worker_outcome(ctx, job, ok).await?;
            return Ok(());
        }
        // A serving target: the worker records first, refused once a recovery claimed the job;
        // only then does it report the status, so a late worker never overwrites the
        // recovery's status (a status left unreported heals: the target serves).
        self.deps.store.record_worker_outcome(ctx, job, ok).await?;
        for attempt in 0..3 {
            match self
                .deps
                .provider
                .restore_status(ctx.tenant, job.target, serving)
                .await
            {
                Ok(()) => break,
                Err(e) => {
                    tracing::warn!(restore = %job.id, attempt, error = %e, "the status of a settled restore was not reported");
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            }
        }
        Ok(())
    }

    /// Installs the safety snapshot again. The database as it is now becomes the snapshot of
    /// the safety point in turn, so a rollback loses no write either (also when the failure
    /// came before the swap, which a recovery cannot tell).
    async fn undo_failed_restore(
        &self,
        ctx: &Context,
        job: &RestoreJob,
        lock: &mut migrations::MigrationLock,
    ) -> Result<()> {
        let before = job.before.ok_or_else(|| Error::not_found("safety point"))?;
        let safety = self.safety_mark(ctx, job, before).await?;
        // A process that stopped inside the swap left the database closed to connections.
        let (row, engine) = self.reopen_source(ctx, job).await?;
        let key = self
            .deps
            .queries
            .keys
            .engine_key(ctx.tenant, row.key_node_id)
            .await?;
        self.install_snapshot(
            ctx,
            job,
            &row,
            &*engine,
            (before, &safety),
            &key,
            Some(&safety),
            lock,
        )
        .await
        .map_err(|f| f.error)
    }

    /// Opens the source of `job` again if an interrupted drain or swap left it closed to
    /// connections (a no-op when it is open). Any failure keeps the job unfinished, so the
    /// sweeper tries again.
    async fn reopen_source(
        &self,
        ctx: &Context,
        job: &RestoreJob,
    ) -> Result<(DatabaseRow, Arc<dyn DatabaseEngine>)> {
        let d = &self.deps;
        let row = d
            .store
            .get(ctx.tenant, job.source)
            .await?
            .ok_or_else(|| Error::not_found("database"))?;
        let engine = d
            .engines
            .get(row.engine)
            .cloned()
            .ok_or_else(|| engine_not_available(row.engine))?;
        engine
            .reopen_after_interrupted_restore(&row.database_ref())
            .await
            .map_err(|e| {
                tracing::warn!(restore = %job.id, error = %e, "the database could not be opened");
                Error::Api(query::not_ready_error())
            })?;
        Ok((row, engine))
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
                let Ok(mut lock) = svc
                    .deps
                    .store
                    .lock_migrations(tenant, source, migrations::SWEEP_LOCK_WAIT)
                    .await
                else {
                    continue;
                };
                if let Ok(Some(job)) = svc.deps.store.unfinished_restore(tenant, source, id).await
                    && lock.held().await
                {
                    let ctx = Context {
                        tenant,
                        actor: Actor::user(job.user),
                        scope: None,
                        idempotency_key: None,
                    };
                    if svc
                        .finish_restore(&ctx, &job, Outcome::FailedMaybeChanged, &mut lock, true)
                        .await
                        .is_err()
                    {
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
