//! The memory engine (card E-1): a fake [`DatabaseEngine`] for unit tests, on SQLite in memory.
//!
//! Each database is one in-memory SQLite connection with a guard (`guard.rs`): an authorizer
//! that refuses transaction control, `ATTACH`, unsafe `PRAGMA`s and DDL of the kinds other than
//! `owner`, and a progress handler for the timeout. The roles are names in a `ruum_roles`
//! table (the stand-in of the Ruum objects); the kinds differ only in their rights (read-only,
//! writes, schema changes). Restore points are SQL dumps in memory.
//!
//! App roles (card D-5) are bookkeeping only: the roles per database, kind and binding, and
//! whether they are suspended. An app has no network path to a memory database, so
//! `app_credentials` answers [`EngineError::Unsupported`]. A copy and a restore into a new
//! database get no app role; a restore in place keeps them.
//!
//! The memory engine has no lens: a `masked_read` or `masked_write` session reads the real
//! values. No card of step 2 owns a memory lens (card Q-3 fills the lens of the SQLite engine,
//! `sqlite/lens.rs`, not this one). So a privacy test of reads must not run on the memory
//! engine: it would pass without masking. A masked copy (card D-3b, `mask.rs`) masks the stored
//! rows of the copy, so a masked branch or copy made on the memory engine holds no real
//! personal or secret value.

mod conn;
mod dump;
mod guard;
mod mask;
#[cfg(test)]
mod tests;

use crate::DatabaseEngine;
use crate::error::EngineError;
use crate::key::PseudonymKey;
use crate::model::*;
use crate::role::{RoleKind, RoleRef};
use async_trait::async_trait;
use guard::Guard;
use rusqlite::Connection;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use time::OffsetDateTime;
use tokio::sync::{Mutex, OwnedMutexGuard};
use uuid::Uuid;

/// The cluster ID of every memory database.
pub const MEMORY_CLUSTER: &str = "memory";

/// A step of the lens of a database, recorded for tests (decision 0004-34 f: the views are
/// dropped before `up` and rebuilt from the catalog sync after it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LensEvent {
    /// The lens views were dropped.
    Dropped,
    /// `up` ran in an `owner` session; `ok` is false when it failed and was rolled back.
    Up { ok: bool },
    /// The catalog was read and handed to the caller's sync.
    Synced,
    /// The lens views were rebuilt from this spec.
    Rebuilt(LensSpec),
}

struct MemDb {
    conn: Connection,
    guard: Arc<Guard>,
    roles: Vec<EngineRole>,
    /// The installed pseudonym key. Kept in Rust only, never in the database (decision 0004-29).
    #[allow(dead_code)] // the memory lens uses it with card Q-3
    key: PseudonymKey,
    /// The key of the latest connection (SQLite registers it per connection).
    #[allow(dead_code)] // the memory lens uses it with card Q-3
    connection_key: Option<PseudonymKey>,
    points: Vec<(RestorePointMark, String)>,
    lens: Vec<LensEvent>,
    /// The app roles (card D-5).
    app_roles: Vec<MemAppRole>,
    /// The apps of the database are suspended (it is in the trash).
    apps_suspended: bool,
    /// Set by `drop_database` under the lock. A call that got the handle before the drop and
    /// waited on the lock finds the database gone.
    dropped: bool,
}

#[derive(Clone)]
struct MemAppRole {
    kind: RoleKind,
    binding: Uuid,
    role_name: String,
    suspended: bool,
}

impl MemAppRole {
    fn public(&self, db: &DatabaseRef) -> AppRole {
        AppRole {
            database: db.clone(),
            kind: self.kind,
            binding: self.binding,
            role_name: self.role_name.clone(),
            suspended: self.suspended,
        }
    }
}

/// The app role of `role` (an app kind with a binding), or `InvalidRole`.
fn app_key(role: &RoleRef) -> Result<(RoleKind, Uuid), EngineError> {
    match role.binding() {
        Some(b) if role.kind().is_app() => Ok((role.kind(), b)),
        _ => Err(EngineError::InvalidRole(format!(
            "{} is not an app role",
            role.kind().as_str()
        ))),
    }
}

struct Entry {
    tenant_id: Uuid,
    node_id: Uuid,
    /// [`DatabaseEngine::mark_in_use`].
    in_use: bool,
    db: Arc<Mutex<MemDb>>,
}

/// The memory engine. Cheap to share (`Arc`); databases live as long as the engine.
#[derive(Default)]
pub struct MemoryEngine {
    dbs: crate::lock::Mutex<HashMap<String, Entry>>,
    /// Fault injection for tests (card DB-COPY, T-206): next N `create_restore_point` calls fail.
    fail_restore_point: AtomicUsize,
    /// Fault injection for tests (card DB-COPY, T-206): next N `restore_in_place_keeping` calls fail.
    fail_restore_in_place: AtomicUsize,
    /// Fault injection for tests (card DBCOPY): next N `copy_database` calls fail half way.
    fail_copy: AtomicUsize,
    /// Fault injection for tests (card DB-GATE): next N `create_app_role` calls fail.
    fail_app_role: AtomicUsize,
    /// Fault injection for tests (card DB-GATE): next N `drop_app_role` calls fail.
    fail_app_role_drop: AtomicUsize,
    /// Calls of `reopen_after_interrupted_restore`, for tests (card DBCOPY).
    reopened: AtomicUsize,
}

fn take_fault(counter: &AtomicUsize) -> bool {
    counter
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
}

fn neutral_name(prefix: &str) -> String {
    let bytes: [u8; 8] = rand::random();
    format!("{prefix}{}", hex::encode(bytes))
}

fn new_roles() -> Vec<EngineRole> {
    RoleKind::ALL
        .into_iter()
        .map(|kind| EngineRole {
            kind,
            binding: None,
            role_name: neutral_name("r_"),
        })
        .collect()
}

/// Runs blocking SQLite work on a database while holding its lock; gives the lock back.
async fn blocking<T, F>(
    guard: OwnedMutexGuard<MemDb>,
    f: F,
) -> Result<(OwnedMutexGuard<MemDb>, T), EngineError>
where
    T: Send + 'static,
    F: FnOnce(&mut MemDb) -> T + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let mut guard = guard;
        let out = f(&mut guard);
        (guard, out)
    })
    .await
    .map_err(|e| EngineError::Internal(e.to_string()))
}

impl MemoryEngine {
    pub fn new() -> Self {
        Self::default()
    }

    fn handle(&self, db: &DatabaseRef) -> Result<Arc<Mutex<MemDb>>, EngineError> {
        if db.cluster != MEMORY_CLUSTER {
            return Err(EngineError::NotFound);
        }
        let dbs = self.dbs.lock();
        match dbs.get(&db.engine_name) {
            Some(e) if e.tenant_id == db.tenant_id && e.node_id == db.node_id => Ok(e.db.clone()),
            _ => Err(EngineError::NotFound),
        }
    }

    async fn lock(&self, db: &DatabaseRef) -> Result<OwnedMutexGuard<MemDb>, EngineError> {
        let guard = self.handle(db)?.lock_owned().await;
        if guard.dropped {
            return Err(EngineError::NotFound);
        }
        Ok(guard)
    }

    async fn run<T, F>(&self, db: &DatabaseRef, f: F) -> Result<T, EngineError>
    where
        T: Send + 'static,
        F: FnOnce(&mut MemDb) -> Result<T, EngineError> + Send + 'static,
    {
        let guard = self.lock(db).await?;
        blocking(guard, f).await?.1
    }

    /// Makes a database from a dump (empty for a new one) and registers it. With `mask`, the
    /// loaded rows are masked with the source's key before the database is registered.
    async fn make(
        &self,
        new: &NewDatabase,
        dump: Option<String>,
        key: &PseudonymKey,
        mask: Option<(MaskPlan, PseudonymKey)>,
    ) -> Result<CreatedDatabase, EngineError> {
        let roles = new_roles();
        let key = key.clone();
        let roles2 = roles.clone();
        let made =
            tokio::task::spawn_blocking(move || -> Result<(MemDb, Vec<String>), EngineError> {
                let guard = Guard::new();
                let conn = conn::open(&guard)?;
                conn::install_ruum_objects(&conn, &roles2)?;
                if let Some(dump) = dump {
                    conn::load(&conn, &dump)?;
                }
                let left_out = match &mask {
                    Some((plan, source_key)) => mask::mask(&conn, plan, source_key)?,
                    None => Vec::new(),
                };
                Ok((
                    MemDb {
                        conn,
                        guard,
                        roles: roles2,
                        key,
                        connection_key: None,
                        points: Vec::new(),
                        lens: Vec::new(),
                        app_roles: Vec::new(),
                        apps_suspended: false,
                        dropped: false,
                    },
                    left_out,
                ))
            })
            .await
            .map_err(|e| EngineError::Internal(e.to_string()))??;
        let (db, left_out) = made;
        let mut dbs = self.dbs.lock();
        let engine_name = new
            .engine_name
            .clone()
            .unwrap_or_else(|| neutral_name("d_"));
        if dbs.contains_key(&engine_name) {
            return Err(EngineError::Internal(format!(
                "the database {engine_name} exists"
            )));
        }
        dbs.insert(
            engine_name.clone(),
            Entry {
                tenant_id: new.tenant_id,
                node_id: new.node_id,
                in_use: false,
                db: Arc::new(Mutex::new(db)),
            },
        );
        Ok(CreatedDatabase {
            database: DatabaseRef {
                tenant_id: new.tenant_id,
                node_id: new.node_id,
                cluster: MEMORY_CLUSTER.to_string(),
                engine_name,
            },
            roles,
            left_out,
        })
    }

    /// Fails the next `count` calls to `create_restore_point` with an engine error (tests, T-206).
    pub fn fail_next_restore_point(&self, count: usize) {
        self.fail_restore_point.store(count, Ordering::SeqCst);
    }

    /// Fails the next `count` calls to `restore_in_place_keeping` with an unchanged engine error
    /// (tests, T-206).
    pub fn fail_next_restore_in_place(&self, count: usize) {
        self.fail_restore_in_place.store(count, Ordering::SeqCst);
    }

    /// Fails the next `count` calls to `copy_database` after the new database is made, as a
    /// process that cannot clean up behind itself (tests, card DBCOPY).
    pub fn fail_next_copy(&self, count: usize) {
        self.fail_copy.store(count, Ordering::SeqCst);
    }

    /// Fails the next `count` calls to `create_app_role` (tests, card DB-GATE).
    pub fn fail_next_app_role(&self, count: usize) {
        self.fail_app_role.store(count, Ordering::SeqCst);
    }

    /// Fails the next `count` calls to `drop_app_role` (tests, card DB-GATE).
    pub fn fail_next_app_role_drop(&self, count: usize) {
        self.fail_app_role_drop.store(count, Ordering::SeqCst);
    }

    /// How often a database was opened again after an interrupted operation (tests).
    pub fn reopened(&self) -> usize {
        self.reopened.load(Ordering::SeqCst)
    }

    /// The lens steps recorded for a database (tests).
    pub async fn lens_events(&self, db: &DatabaseRef) -> Result<Vec<LensEvent>, EngineError> {
        Ok(self.lock(db).await?.lens.clone())
    }

    /// The role names of a database, as `create_database` returned them (tests).
    pub async fn roles(&self, db: &DatabaseRef) -> Result<Vec<EngineRole>, EngineError> {
        Ok(self.lock(db).await?.roles.clone())
    }

    /// Tests only: let transaction control through the authorizer of a database, so a test can
    /// show that the check after each statement catches it.
    #[cfg(test)]
    pub(crate) async fn allow_transaction_control(&self, db: &DatabaseRef, allow: bool) {
        self.lock(db)
            .await
            .unwrap()
            .guard
            .set_allow_transaction_control(allow);
    }

    /// Reads the catalog, calls `sync` and rebuilds the lens, in one transaction.
    async fn sync_and_rebuild(
        guard: OwnedMutexGuard<MemDb>,
        sync: &dyn CatalogSync,
    ) -> Result<(OwnedMutexGuard<MemDb>, Catalog), EngineError> {
        let (guard, read) = blocking(guard, |db| {
            db.conn.execute_batch("BEGIN").map_err(conn::internal)?;
            match conn::catalog(&db.conn) {
                Ok(c) => {
                    db.lens.push(LensEvent::Synced);
                    Ok(c)
                }
                Err(e) => {
                    let _ = db.conn.execute_batch("ROLLBACK");
                    Err(e)
                }
            }
        })
        .await?;
        let catalog = read?;
        let spec = sync.sync(&catalog).await;
        let (guard, done) = blocking(guard, move |db| {
            let spec = match spec {
                Ok(spec) => spec,
                Err(e) => {
                    let _ = db.conn.execute_batch("ROLLBACK");
                    return Err(EngineError::CatalogSync(e.to_string()));
                }
            };
            // The memory lens has no views until card Q-3; the rebuild is recorded only.
            db.lens.push(LensEvent::Rebuilt(spec));
            db.conn.execute_batch("COMMIT").map_err(|e| {
                conn::rollback_if_open(&db.conn);
                conn::internal(e)
            })
        })
        .await?;
        done?;
        Ok((guard, catalog))
    }
}

#[async_trait]
impl DatabaseEngine for MemoryEngine {
    fn kind(&self) -> EngineKind {
        EngineKind::Sqlite
    }

    async fn create_database(
        &self,
        new: &NewDatabase,
        key: &PseudonymKey,
    ) -> Result<CreatedDatabase, EngineError> {
        self.make(new, None, key, None).await
    }

    async fn drop_database(&self, db: &DatabaseRef) -> Result<(), EngineError> {
        // Take the lock first, so a running statement ends before the database goes.
        let mut held = self.lock(db).await?;
        held.dropped = true;
        self.dbs.lock().remove(&db.engine_name);
        Ok(())
    }

    fn new_database_ref(&self, tenant_id: Uuid, node_id: Uuid) -> DatabaseRef {
        DatabaseRef {
            tenant_id,
            node_id,
            cluster: MEMORY_CLUSTER.to_string(),
            engine_name: neutral_name("d_"),
        }
    }

    async fn drop_unfinished(
        &self,
        db: &DatabaseRef,
        _with_roles: bool,
    ) -> Result<bool, EngineError> {
        if db.cluster != MEMORY_CLUSTER {
            return Err(EngineError::NotFound);
        }
        let mut dbs = self.dbs.lock();
        if dbs.get(&db.engine_name).is_some_and(|e| e.in_use) {
            return Ok(false);
        }
        dbs.remove(&db.engine_name);
        Ok(true)
    }

    async fn mark_in_use(&self, db: &DatabaseRef) -> Result<(), EngineError> {
        self.handle(db)?;
        if let Some(e) = self.dbs.lock().get_mut(&db.engine_name) {
            e.in_use = true;
        }
        Ok(())
    }

    async fn unmarked(&self, names: &[String]) -> Result<Vec<String>, EngineError> {
        let dbs = self.dbs.lock();
        let unmarked = |n: &&String| dbs.get(*n).is_some_and(|e| !e.in_use);
        Ok(names.iter().filter(unmarked).cloned().collect())
    }

    async fn unknown_databases(
        &self,
        known: &[String],
    ) -> Result<Vec<UnknownDatabase>, EngineError> {
        let mut out: Vec<UnknownDatabase> = self
            .dbs
            .lock()
            .iter()
            .filter(|(name, _)| !known.contains(name))
            .map(|(name, e)| UnknownDatabase {
                database: DatabaseRef {
                    tenant_id: e.tenant_id,
                    node_id: e.node_id,
                    cluster: MEMORY_CLUSTER.to_string(),
                    engine_name: name.clone(),
                },
                in_use: e.in_use,
            })
            .collect();
        out.sort_by(|a, b| a.database.engine_name.cmp(&b.database.engine_name));
        Ok(out)
    }

    async fn catalog(&self, db: &DatabaseRef) -> Result<Catalog, EngineError> {
        self.run(db, |db| conn::catalog(&db.conn)).await
    }

    async fn answers(
        &self,
        db: &DatabaseRef,
        _within: std::time::Duration,
    ) -> Result<(), EngineError> {
        self.run(db, |db| conn::size_bytes(&db.conn).map(|_| ()))
            .await
    }

    async fn view_definitions(
        &self,
        db: &DatabaseRef,
        names: &[String],
        limits: ViewLimits,
    ) -> Result<Vec<ViewDefinition>, EngineError> {
        let names = names.to_vec();
        self.run(db, move |db| {
            conn::view_definitions(&db.conn, &names, limits)
        })
        .await
    }

    async fn size_bytes(&self, db: &DatabaseRef) -> Result<u64, EngineError> {
        self.run(db, |db| conn::size_bytes(&db.conn)).await
    }

    async fn execute(
        &self,
        role: &RoleRef,
        key: &PseudonymKey,
        request: &StatementRequest,
    ) -> Result<StatementOutcome, EngineError> {
        role.require_platform()?;
        let kind = role.kind();
        let key = key.clone();
        let request = request.clone();
        self.run(role.database(), move |db| {
            db.connection_key = Some(key);
            conn::execute(&db.conn, &db.guard, kind, &request)
        })
        .await
    }

    async fn apply_migration(
        &self,
        db: &DatabaseRef,
        key: &PseudonymKey,
        request: &MigrationRequest,
        sync: &dyn CatalogSync,
    ) -> Result<MigrationOutcome, EngineError> {
        let guard = self.lock(db).await?;
        let key = key.clone();
        let request = request.clone();
        let dry_run = request.dry_run;
        // 1. Drop the lens views; 2. run `up` as owner in one transaction.
        let (guard, up) = blocking(guard, move |db| {
            db.connection_key = Some(key);
            db.lens.push(LensEvent::Dropped);
            let up = conn::run_up(&db.conn, &db.guard, &request);
            db.lens.push(LensEvent::Up { ok: up.is_ok() });
            up
        })
        .await?;
        if up.is_ok() && !dry_run {
            sync.up_committed();
        }
        // 3. Sync the catalog and rebuild the lens views, also after a failed `up`.
        let synced = Self::sync_and_rebuild(guard, sync).await;
        match (up, synced) {
            (Err(e), _) => Err(EngineError::MigrationFailed(Box::new(e))),
            (Ok(_), Err(e @ EngineError::CatalogSync(_))) => Err(e),
            (Ok(_), Err(e)) => Err(EngineError::CatalogSync(e.to_string())),
            (Ok(catalog), Ok(_)) => Ok(MigrationOutcome {
                catalog,
                closed_to_public: Vec::new(),
            }),
        }
    }

    async fn sync_lens(
        &self,
        db: &DatabaseRef,
        key: &PseudonymKey,
        sync: &dyn CatalogSync,
    ) -> Result<Catalog, EngineError> {
        let mut guard = self.lock(db).await?;
        guard.connection_key = Some(key.clone());
        Ok(Self::sync_and_rebuild(guard, sync).await?.1)
    }

    async fn copy_database(
        &self,
        source: &DatabaseRef,
        source_key: &PseudonymKey,
        new: &NewDatabase,
        data: &CopyData,
        key: &PseudonymKey,
    ) -> Result<CreatedDatabase, EngineError> {
        let (with_rows, mask) = match data {
            CopyData::Full => (true, None),
            CopyData::SchemaOnly(_) => (false, None),
            // The rows go with the dump and are masked in the copy before it is registered:
            // no session ever reaches the copy with values in clear.
            CopyData::Masked(plan) => (true, Some((plan.clone(), source_key.clone()))),
        };
        let dump = self
            .run(source, move |db| {
                dump::dump(&db.conn, with_rows).map_err(conn::internal)
            })
            .await?;
        let made = self.make(new, Some(dump), key, mask).await?;
        if take_fault(&self.fail_copy) {
            return Err(EngineError::Internal("injected copy failure".to_string()));
        }
        Ok(made)
    }

    async fn reopen_after_interrupted_restore(&self, db: &DatabaseRef) -> Result<(), EngineError> {
        self.handle(db)?;
        self.reopened.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn supports_restore_points(&self) -> bool {
        true
    }

    async fn create_restore_point(
        &self,
        db: &DatabaseRef,
    ) -> Result<RestorePointMark, EngineError> {
        if take_fault(&self.fail_restore_point) {
            return Err(EngineError::Internal(
                "injected restore point failure".to_string(),
            ));
        }
        self.run(db, |db| {
            crate::check_snapshot_capacity(db.points.len())?;
            let snapshot = dump::dump(&db.conn, true).map_err(conn::internal)?;
            let now = OffsetDateTime::now_utc();
            // The control database stores microseconds.
            let mut at = now
                .replace_nanosecond(now.nanosecond() / 1000 * 1000)
                .unwrap();
            if let Some((last, _)) = db.points.last()
                && at <= last.at
            {
                at = last.at + time::Duration::microseconds(1);
            }
            let mark = RestorePointMark { at, wal_lsn: None };
            db.points.push((mark.clone(), snapshot));
            Ok(mark)
        })
        .await
    }

    async fn restore_point_marks(
        &self,
        db: &DatabaseRef,
    ) -> Result<Vec<RestorePointMark>, EngineError> {
        self.run(db, |db| {
            Ok(db.points.iter().map(|(m, _)| m.clone()).collect())
        })
        .await
    }

    async fn drop_restore_point(
        &self,
        db: &DatabaseRef,
        mark: &RestorePointMark,
    ) -> Result<(), EngineError> {
        let mark = mark.clone();
        self.run(db, move |db| {
            db.points.retain(|(m, _)| m != &mark);
            Ok(())
        })
        .await
    }

    async fn restore_into_new(
        &self,
        source: &DatabaseRef,
        at: &RestorePointMark,
        new: &NewDatabase,
        key: &PseudonymKey,
    ) -> Result<CreatedDatabase, EngineError> {
        let at = at.clone();
        let snapshot = self
            .run(source, move |db| {
                db.points
                    .iter()
                    .find(|(m, _)| *m == at)
                    .map(|(_, s)| s.clone())
                    .ok_or(EngineError::RestorePointNotFound)
            })
            .await?;
        self.make(new, Some(snapshot), key, None).await
    }

    async fn restore_in_place(
        &self,
        db: &DatabaseRef,
        at: &RestorePointMark,
        key: &PseudonymKey,
    ) -> Result<(), EngineError> {
        let at = at.clone();
        let key = key.clone();
        self.run(db, move |db| {
            let snapshot = db
                .points
                .iter()
                .find(|(m, _)| *m == at)
                .map(|(_, s)| s.clone())
                .ok_or(EngineError::RestorePointNotFound)?;
            let guard = Guard::new();
            let fresh = conn::open(&guard)?;
            conn::install_ruum_objects(&fresh, &db.roles)?;
            conn::load(&fresh, &snapshot)?;
            db.conn = fresh;
            db.guard = guard;
            db.key = key;
            db.connection_key = None;
            Ok(())
        })
        .await
    }

    async fn restore_in_place_keeping(
        &self,
        db: &DatabaseRef,
        at: &RestorePointMark,
        key: &PseudonymKey,
        safety: &RestorePointMark,
        fence: &dyn crate::Fence,
    ) -> Result<(), crate::RestoreFailure> {
        if !fence.holds().await {
            return Err(crate::RestoreFailure {
                error: EngineError::NotReady,
                changed: false,
            });
        }
        if take_fault(&self.fail_restore_in_place) {
            return Err(crate::RestoreFailure {
                error: EngineError::Internal("injected restore failure".to_string()),
                changed: false,
            });
        }
        let (at, safety, key) = (at.clone(), safety.clone(), key.clone());
        // The safety point gets the database as it is right before the swap (its snapshot is
        // read first: `at` may be `safety`).
        self.run(db, move |db| {
            let find = |db: &MemDb, mark: &RestorePointMark| {
                db.points
                    .iter()
                    .position(|(m, _)| m == mark)
                    .ok_or(EngineError::RestorePointNotFound)
            };
            let snapshot = db.points[find(db, &at)?].1.clone();
            let slot = find(db, &safety)?;
            let now = dump::dump(&db.conn, true).map_err(conn::internal)?;
            let guard = Guard::new();
            let fresh = conn::open(&guard)?;
            conn::install_ruum_objects(&fresh, &db.roles)?;
            conn::load(&fresh, &snapshot)?;
            db.points[slot].1 = now;
            db.conn = fresh;
            db.guard = guard;
            db.key = key;
            db.connection_key = None;
            Ok(())
        })
        .await
        .map_err(|error| crate::RestoreFailure {
            error,
            changed: false,
        })
    }

    async fn export(&self, db: &DatabaseRef, format: ExportFormat) -> Result<Export, EngineError> {
        if format != ExportFormat::Sql {
            return Err(EngineError::Unsupported(
                "the native SQLite file export is card E-3".to_string(),
            ));
        }
        let text = self
            .run(db, |db| dump::dump(&db.conn, true).map_err(conn::internal))
            .await?;
        let chunk: Result<bytes::Bytes, EngineError> = Ok(bytes::Bytes::from(text));
        Ok(Export {
            format,
            content_type: "application/sql",
            body: Box::pin(futures::stream::iter([chunk])),
        })
    }

    async fn create_app_role(
        &self,
        db: &DatabaseRef,
        kind: RoleKind,
        binding: Uuid,
    ) -> Result<AppRole, EngineError> {
        if !kind.is_app() {
            return Err(EngineError::InvalidRole(format!(
                "{} is not an app kind",
                kind.as_str()
            )));
        }
        if take_fault(&self.fail_app_role) {
            return Err(EngineError::Internal(
                "the app role failed by the test".into(),
            ));
        }
        let mut held = self.lock(db).await?;
        if let Some(r) = held
            .app_roles
            .iter()
            .find(|r| r.kind == kind && r.binding == binding)
        {
            return Ok(r.public(db));
        }
        let role = MemAppRole {
            kind,
            binding,
            role_name: neutral_name("r_"),
            suspended: held.apps_suspended,
        };
        held.app_roles.push(role.clone());
        Ok(role.public(db))
    }

    async fn app_roles(&self, db: &DatabaseRef) -> Result<Vec<AppRole>, EngineError> {
        let held = self.lock(db).await?;
        Ok(held.app_roles.iter().map(|r| r.public(db)).collect())
    }

    async fn app_credentials(
        &self,
        role: &RoleRef,
        _valid_for: std::time::Duration,
    ) -> Result<AppCredentials, EngineError> {
        let (kind, binding) = app_key(role)?;
        let held = self.lock(role.database()).await?;
        if !held
            .app_roles
            .iter()
            .any(|r| r.kind == kind && r.binding == binding)
        {
            return Err(EngineError::InvalidRole("no such app role".to_string()));
        }
        if held.apps_suspended {
            return Err(EngineError::PermissionDenied(
                "app_role_suspended".to_string(),
            ));
        }
        Err(EngineError::Unsupported(
            "the memory engine has no network path for an app; app credentials need the \
             Postgres engine"
                .to_string(),
        ))
    }

    async fn suspend_app_role(&self, role: &RoleRef) -> Result<(), EngineError> {
        let (kind, binding) = app_key(role)?;
        let mut held = self.lock(role.database()).await?;
        for r in held
            .app_roles
            .iter_mut()
            .filter(|r| r.kind == kind && r.binding == binding)
        {
            r.suspended = true;
        }
        Ok(())
    }

    async fn resume_app_role(&self, role: &RoleRef) -> Result<(), EngineError> {
        let (kind, binding) = app_key(role)?;
        let mut held = self.lock(role.database()).await?;
        if held.apps_suspended {
            return Err(EngineError::PermissionDenied(
                "app_role_suspended".to_string(),
            ));
        }
        for r in held
            .app_roles
            .iter_mut()
            .filter(|r| r.kind == kind && r.binding == binding)
        {
            r.suspended = false;
        }
        Ok(())
    }

    async fn drop_app_role(&self, role: &RoleRef) -> Result<(), EngineError> {
        let (kind, binding) = app_key(role)?;
        if take_fault(&self.fail_app_role_drop) {
            return Err(EngineError::Internal(
                "the app role failed by the test".into(),
            ));
        }
        let mut held = self.lock(role.database()).await?;
        held.app_roles
            .retain(|r| !(r.kind == kind && r.binding == binding));
        Ok(())
    }

    async fn suspend_app_access(&self, db: &DatabaseRef) -> Result<(), EngineError> {
        let mut held = self.lock(db).await?;
        held.apps_suspended = true;
        for r in held.app_roles.iter_mut() {
            r.suspended = true;
        }
        Ok(())
    }

    async fn resume_app_access(&self, db: &DatabaseRef) -> Result<(), EngineError> {
        let mut held = self.lock(db).await?;
        held.apps_suspended = false;
        for r in held.app_roles.iter_mut() {
            r.suspended = false;
        }
        Ok(())
    }
}
