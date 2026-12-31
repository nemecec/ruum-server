//! `TRUNCATE` for a caller that is not the owner ([`crate::DatabaseEngine::truncate_tables`],
//! card A2W).
//!
//! Postgres lets only the owner of a table (or a role with the right `TRUNCATE`) empty it, and the
//! lens kinds see views. So the engine does it in an `owner` session, which is safe only when no
//! code of the tenant can run there and no other table is reached. The engine therefore writes the
//! statement itself (`TRUNCATE ONLY public."a", public."b"`, never `CASCADE`), and checks the
//! tables in the same transaction after it holds `ACCESS EXCLUSIVE` on each. A trigger, a child
//! table or a foreign key to a table needs a lock that conflicts with that one, so nothing can
//! change between the check and the `TRUNCATE`.

use super::errors::{self, internal};
use super::{PostgresEngine, session};
use crate::TRUNCATE_PLAIN_TABLES;
use crate::error::EngineError;
use crate::model::DatabaseRef;
use crate::role::RoleKind;
use sqlx::{PgConnection, Row};
use std::time::Duration;

/// One row per name of `$1`: whether the table exists in `public`, and whether it is plain.
const PLAIN: &str = "
select w.name, c.oid is not null as found,
       coalesce(c.relkind = 'r' and not c.relispartition and c.relpersistence <> 't'
         and not exists (select 1 from pg_catalog.pg_trigger t
                          where t.tgrelid = c.oid and not t.tgisinternal)
         and not exists (select 1 from pg_catalog.pg_inherits i
                          where i.inhparent = c.oid or i.inhrelid = c.oid)
         and not exists (select 1 from pg_catalog.pg_constraint f
                          join pg_catalog.pg_class r on r.oid = f.conrelid
                          where f.contype = 'f' and f.confrelid = c.oid
                            and not (r.relnamespace = c.relnamespace
                                     and r.relname::text = any($1::text[]))), false) as plain
  from pg_catalog.unnest($1::text[]) w(name)
  left join pg_catalog.pg_class c
    on c.relname::text = w.name and c.relnamespace = 'public'::pg_catalog.regnamespace";

async fn check(conn: &mut PgConnection, tables: &[String]) -> Result<(), EngineError> {
    let rows = sqlx::query(PLAIN)
        .persistent(false)
        .bind(tables)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| internal("check the tables of a truncate", e))?;
    for r in &rows {
        if !r.get::<bool, _>("found") {
            return Err(EngineError::Sql {
                code: "42P01".to_string(),
                message: format!("relation \"{}\" does not exist", r.get::<String, _>("name")),
                in_routine: false,
            });
        }
        if !r.get::<bool, _>("plain") {
            return Err(EngineError::StatementNotAllowed(
                TRUNCATE_PLAIN_TABLES.to_string(),
            ));
        }
    }
    Ok(())
}

/// `ONLY public."a", ONLY public."b"`.
fn targets(tables: &[String]) -> String {
    tables
        .iter()
        .map(|t| format!("only public.\"{}\"", t.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(", ")
}

async fn raw(conn: &mut PgConnection, sql: String) -> Result<(), EngineError> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(conn)
        .await
        .map(|_| ())
        .map_err(errors::untrusted)
}

pub(super) async fn truncate_tables(
    engine: &PostgresEngine,
    db: &DatabaseRef,
    tables: &[String],
    timeout: Duration,
    check_only: bool,
) -> Result<(), EngineError> {
    if tables.is_empty() || tables.iter().any(|t| t.is_empty() || t.contains('\0')) {
        return Err(EngineError::StatementNotAllowed(
            TRUNCATE_PLAIN_TABLES.to_string(),
        ));
    }
    let state = engine.resolve(db).await?;
    let _gate = engine.enter(&state).await?;
    let mut lease = engine.pool(&state, RoleKind::Owner).acquire(engine).await?;
    let result = async {
        let conn = lease.conn();
        session::begin(conn, check_only, timeout, None).await?;
        check(conn, tables).await?;
        session::refuse_tenant_code(conn, &state).await?;
        if check_only {
            return raw(conn, "rollback".to_string()).await;
        }
        #[cfg(test)]
        {
            let script = engine.between_checks.lock().take();
            if let Some(script) = script {
                let (mut owner, _) = engine.pool(&state, RoleKind::Owner).open(engine).await?;
                raw(&mut owner, script).await?;
                let _ = sqlx::Connection::close(owner).await;
            }
        }
        raw(
            conn,
            format!("lock table {} in access exclusive mode", targets(tables)),
        )
        .await?;
        check(conn, tables).await?;
        session::refuse_tenant_code(conn, &state).await?;
        raw(conn, format!("truncate table {}", targets(tables))).await?;
        raw(conn, "commit".to_string()).await
    }
    .await;
    match result {
        Ok(()) => lease.release(engine).await,
        // Closing the connection rolls the transaction back.
        Err(_) => lease.close().await,
    }
    result
}
