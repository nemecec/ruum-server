//! Databases that a caller named and did not finish (card DBCOPY): the drop by the exact name,
//! the mark of a database that was handed out, and the list of the names nobody knows.
//!
//! The mark is a comment on the database: `CREATE DATABASE … TEMPLATE` does not copy it, a
//! rename keeps it, and it can be read of a closed database.

use super::errors::internal;
use super::lens::ident;
use super::setup::{self, run};
use super::{PostgresEngine, app_roles, copy, is_db_name};
use crate::{DatabaseRef, EngineError, UnknownDatabase};
use sqlx::{Connection, Row};

const IN_USE: &str = "ruum: in use";

/// Whether the database `name` exists, and then whether it is open and marked.
async fn look(engine: &PostgresEngine, name: &str) -> Result<Option<(bool, bool)>, EngineError> {
    let mut admin = engine.admin().await?;
    let row = sqlx::query(
        "select datallowconn, \
         coalesce(pg_catalog.shobj_description(oid, 'pg_database') = $2, false) \
         from pg_catalog.pg_database where datname = $1",
    )
    .persistent(false)
    .bind(name)
    .bind(IN_USE)
    .fetch_optional(&mut *admin)
    .await
    .map_err(|e| internal("look for an unfinished database", e))?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

pub(super) async fn drop_unfinished(
    engine: &PostgresEngine,
    db: &DatabaseRef,
    with_roles: bool,
) -> Result<bool, EngineError> {
    if db.cluster != engine.config.cluster || !is_db_name(&db.engine_name) {
        return Err(EngineError::NotFound);
    }
    // The look at the mark and the drop are one step for the whole cluster: [`mark_in_use`] of
    // another server takes the same lock, so a database that has the mark is never dropped.
    let lock = app_roles::lifecycle_lock(engine, &db.engine_name).await?;
    let r = drop_locked(engine, db, with_roles).await;
    app_roles::unlock(lock).await;
    r
}

async fn drop_locked(
    engine: &PostgresEngine,
    db: &DatabaseRef,
    with_roles: bool,
) -> Result<bool, EngineError> {
    let name = &db.engine_name;
    let (open, in_use) = match look(engine, name).await? {
        None => {
            engine.forget(name);
            // An earlier try may have stopped between the database and its roles.
            app_roles::drop_marked(engine, name).await?;
            return Ok(true);
        }
        Some(found) => found,
    };
    if in_use {
        return Ok(false);
    }
    // Handed over to its node: the ordinary drop, which also ends its roles. A copy that still
    // holds the names of its source fails the check in there and is dropped by its name only.
    if open && with_roles {
        match copy::drop_database_locked(engine, db).await {
            Ok(()) => return Ok(true),
            Err(_) => tracing::debug!("an unfinished database is dropped by its name"),
        }
    }
    engine.forget(name);
    drop_by_name(engine, name).await?;
    // The roles that the ordinary drop marked before it failed.
    app_roles::drop_marked(engine, name).await?;
    Ok(true)
}

/// Ends the sessions of the database and drops it. `FORCE` is refused while an autovacuum worker
/// is in there (it belongs to a superuser), which is likely right after a copy; the plain drop
/// stops such a worker itself.
pub(super) async fn drop_by_name(engine: &PostgresEngine, name: &str) -> Result<(), EngineError> {
    let mut admin = engine.admin().await?;
    let what = "drop the unfinished database";
    let plain = format!("drop database if exists {}", ident(name));
    if run(&mut admin, what, format!("{plain} with (force)"))
        .await
        .is_ok()
    {
        return Ok(());
    }
    run(&mut admin, what, plain).await
}

/// Under the lifecycle lock, as the look and the drop of [`drop_unfinished`]: one that a drop took
/// before is `NotFound` here.
pub(super) async fn mark_in_use(
    engine: &PostgresEngine,
    db: &DatabaseRef,
) -> Result<(), EngineError> {
    let state = engine.resolve(db).await?;
    let lock = app_roles::lifecycle_lock(engine, &state.name).await?;
    let marked = async {
        let mut admin = engine.admin().await?;
        run(
            &mut admin,
            "mark the database as in use",
            format!("comment on database {} is '{IN_USE}'", ident(&state.name)),
        )
        .await?;
        drop(admin);
        // Postgres only warns when it comments on a database that is gone.
        match look(engine, &state.name).await? {
            Some((_, true)) => Ok(()),
            _ => Err(EngineError::NotFound),
        }
    }
    .await;
    app_roles::unlock(lock).await;
    marked
}

/// After a restore in place another database has the name (best effort: the platform's rows are
/// the first proof, the mark is the second).
pub(super) async fn mark_again(engine: &PostgresEngine, db: &DatabaseRef) {
    if mark_in_use(engine, db).await.is_err() {
        tracing::warn!(database = %db.engine_name, "a restored database has no mark");
    }
}

pub(super) async fn unmarked(
    engine: &PostgresEngine,
    names: &[String],
) -> Result<Vec<String>, EngineError> {
    let mut admin = engine.admin().await?;
    sqlx::query_scalar(
        "select datname::text from pg_catalog.pg_database \
         where datname::text = any($1::text[]) \
         and pg_catalog.shobj_description(oid, 'pg_database') is distinct from $2 \
         order by datname",
    )
    .persistent(false)
    .bind(names)
    .bind(IN_USE)
    .fetch_all(&mut *admin)
    .await
    .map_err(|e| internal("list the databases without a mark", e))
}

pub(super) async fn unknown(
    engine: &PostgresEngine,
    known: &[String],
) -> Result<Vec<UnknownDatabase>, EngineError> {
    let rows = {
        let mut admin = engine.admin().await?;
        sqlx::query(
            "select datname::text, \
             coalesce(pg_catalog.shobj_description(oid, 'pg_database') = $2, false) \
             from pg_catalog.pg_database \
             where datallowconn and datname ~ '^d_[0-9a-f]{16}$' \
             and datname::text <> all($1::text[]) order by datname",
        )
        .persistent(false)
        .bind(known)
        .bind(IN_USE)
        .fetch_all(&mut *admin)
        .await
        .map_err(|e| internal("list the unknown databases", e))?
    };
    let mut out = Vec::new();
    for row in rows {
        let name: String = row.get(0);
        // One that is closed or gone by now, or that has no readable meta data, is left out.
        let Ok(mut conn) = engine.dbhost(&name).await else {
            continue;
        };
        let meta = setup::read_meta(&mut conn).await;
        let _ = conn.close().await;
        let Ok(Some(meta)) = meta else {
            continue;
        };
        out.push(UnknownDatabase {
            database: DatabaseRef {
                tenant_id: meta.tenant_id,
                node_id: meta.node_id,
                cluster: engine.config.cluster.clone(),
                engine_name: name,
            },
            in_use: row.get(1),
        });
    }
    Ok(out)
}
