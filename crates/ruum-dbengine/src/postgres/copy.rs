//! Copies with `CREATE DATABASE ... TEMPLATE`, the drain of a source, restore points and drop.
//!
//! **The drain** (decision 0004-27). PostgreSQL refuses a `TEMPLATE` copy while any session is
//! connected to the source. The engine stops handing out sessions (it takes the database's gate
//! exclusively, so new requests wait up to `request_wait`, then get `database_not_ready`),
//! closes the idle pooled connections of every kind, waits up to `drain_wait` for running
//! statements, then cancels them and ends the remaining sessions, sets `ALLOW_CONNECTIONS
//! false`, takes the copy, and opens the database again. `ruum_dbhost` may not signal the
//! sessions of the per-database roles (it is a member of none of them), so the engine cancels a
//! session from a new session of the same role (a role may signal its own backends).
//!
//! **The hand-over of a copy.** A `TEMPLATE` copy holds the source's objects with the
//! source's owners and grants. Before the copy is handed out, `ruum_dbhost` drops the objects of
//! the source's `mask` (as that `mask`), reassigns the objects of the source's `owner` to the
//! copy's `owner` (`REASSIGN OWNED`, which needs `ruum_dbhost` to hold `INHERIT` membership in
//! the old owner and `INHERIT` and `SET` in the new one; both are revoked right after that
//! step, also on failure), revokes every right of the source's roles in the copy, and builds the
//! copy's grants and functions. At rest `ruum_dbhost` holds membership in no LOGIN kind.
//!
//! A schema-only or masked copy changes tenant tables, and that can run tenant code: triggers,
//! rules, checks, policies. That step never runs on a `ruum_dbhost` connection (review E-2,
//! B-1): the copy's own `owner` runs it in a session of its own, after it disables the enabled
//! triggers and rules of its tables and lifts forced row-level security, and it puts each one
//! back in its old state afterwards. So tenant code runs at most with the rights of the copy's
//! `owner`, which a migration of the copy has anyway. A masked copy also runs no tenant code
//! while values are still in clear: it refuses a table whose checks, index expressions,
//! generated columns or secret columns' domains would call one, or whose index holds a range
//! type with a tenant's canonical or subtype-difference function (`refuse_code_in_the_masking`),
//! and it casts no value of a tenant type (FU1-R10-1 of the Kimi review of run 10). Then
//! `ruum_dbhost` installs the copy's key and builds the lens views.
//!
//! **Restore points.** Point-in-time restore is card E-4. A restore point here is
//! `pg_create_restore_point` (or the current WAL position when `ruum_dbhost` may not call it)
//! plus a snapshot database: a `TEMPLATE` copy with `ALLOW_CONNECTIONS false`, no grant and
//! `ruum_meta.ident.state = 'snapshot'`, so no reference resolves to it. A restore copies the
//! snapshot back (into a new database, or in place by swapping names). Snapshots go with their
//! database.

use super::allow;
use super::app_roles;
use super::errors::{internal, sqlstate};
use super::lens::{self, ident};
use super::setup::{self, run};
use super::{DbState, Meta, PostgresEngine, is_db_name, neutral_name};
use crate::RestoreFailure;
use crate::error::EngineError;
use crate::key::PseudonymKey;
use crate::model::*;
use crate::role::RoleKind;
use sqlx::{Connection, PgConnection, Row};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use time::OffsetDateTime;
use tokio::sync::RwLockWriteGuard;

/// Cancels (or ends) every session of the database's roles, from a session of each role. The
/// sessions of its app roles (`apps`, card D-5) are signalled with the app roles' privileges
/// ([`app_roles::signal`]): an app role is never logged in as by the platform.
async fn signal_sessions(
    engine: &PostgresEngine,
    state: &DbState,
    apps: &[String],
    terminate: bool,
) -> Result<usize, EngineError> {
    let rows = {
        let mut admin = engine.admin().await?;
        sqlx::query(
            "select usename::text, pg_catalog.array_agg(pid) from pg_catalog.pg_stat_activity \
              where datname = $1 and pid <> pg_catalog.pg_backend_pid() group by usename",
        )
        .persistent(false)
        .bind(&state.name)
        .fetch_all(&mut *admin)
        .await
        .map_err(|e| internal("list the sessions of the database", e))?
    };
    let mut signalled = 0;
    let func = if terminate {
        "pg_catalog.pg_terminate_backend"
    } else {
        "pg_catalog.pg_cancel_backend"
    };
    let mut app_users = Vec::new();
    for row in rows {
        let user: Option<String> = row.get(0);
        let pids: Vec<i32> = row.get(1);
        let Some(user) = user else { continue };
        if apps.contains(&user) {
            app_users.push(user);
            continue;
        }
        let sql = format!("select {func}(p) from pg_catalog.unnest($1::int4[]) p");
        if user == "ruum_dbhost" {
            let mut admin = engine.admin().await?;
            let _ = sqlx::query(sqlx::AssertSqlSafe(sql))
                .persistent(false)
                .bind(&pids)
                .execute(&mut *admin)
                .await;
            signalled += pids.len();
            continue;
        }
        let Some(role) = state.meta.roles.iter().find(|r| r.role_name == user) else {
            continue;
        };
        if role.kind == RoleKind::Mask {
            continue;
        }
        let pool = engine.pool(state, role.kind);
        let Ok((mut conn, _)) = pool.open(engine).await else {
            continue;
        };
        let _ = sqlx::query(sqlx::AssertSqlSafe(sql))
            .persistent(false)
            .bind(&pids)
            .execute(&mut conn)
            .await;
        let _ = conn.close().await;
        signalled += pids.len();
    }
    signalled += app_roles::signal(engine, &app_users, Some(&state.name), terminate).await?;
    Ok(signalled)
}

/// The number of sessions connected to a database.
async fn session_count(engine: &PostgresEngine, name: &str) -> Result<i64, EngineError> {
    let mut admin = engine.admin().await?;
    let row = sqlx::query(
        "select count(*) from pg_catalog.pg_stat_activity \
          where datname = $1 and pid <> pg_catalog.pg_backend_pid()",
    )
    .persistent(false)
    .bind(name)
    .fetch_one(&mut *admin)
    .await
    .map_err(|e| internal("count the sessions", e))?;
    Ok(row.get(0))
}

pub(crate) async fn set_allow_connections(
    engine: &PostgresEngine,
    name: &str,
    allow: bool,
) -> Result<(), EngineError> {
    let mut admin = engine.admin().await?;
    run(
        &mut admin,
        "allow or refuse connections",
        format!("alter database {} allow_connections {allow}", ident(name)),
    )
    .await
}

/// Drains a database (decision 0004-27). Holds its gate exclusively until the guard drops;
/// the caller opens the database again with [`resume`].
pub(crate) async fn drain<'a>(
    engine: &PostgresEngine,
    state: &'a DbState,
) -> Result<RwLockWriteGuard<'a, ()>, EngineError> {
    // The app roles of the database (card D-5): their sessions end with the drain too.
    let apps = app_roles::names(engine, &state.name).await?;
    let waiting = state.gate.write();
    tokio::pin!(waiting);
    // New requests wait from now on (the write lock is queued). Close what is idle.
    let first = tokio::time::timeout(Duration::from_millis(1), &mut waiting).await;
    for pool in state.all_pools() {
        pool.close_all().await;
    }
    let guard = match first {
        Ok(g) => g,
        Err(_) => match tokio::time::timeout(engine.config.drain_wait, &mut waiting).await {
            Ok(g) => g,
            Err(_) => {
                // Cancel the running statements, then end the sessions that are left.
                signal_sessions(engine, state, &apps, false).await?;
                match tokio::time::timeout(Duration::from_secs(1), &mut waiting).await {
                    Ok(g) => g,
                    Err(_) => {
                        signal_sessions(engine, state, &apps, true).await?;
                        tokio::time::timeout(Duration::from_secs(30), &mut waiting)
                            .await
                            .map_err(|_| {
                                EngineError::Internal("the drain did not finish".to_string())
                            })?
                    }
                }
            }
        },
    };
    for pool in state.all_pools() {
        pool.close_all().await;
    }
    // Sessions of other engine processes, or ones that just ended: end them, then close.
    let started = Instant::now();
    loop {
        if session_count(engine, &state.name).await? == 0 {
            break;
        }
        if started.elapsed() > Duration::from_secs(10) {
            return Err(EngineError::Internal(
                "the database still has sessions after the drain".to_string(),
            ));
        }
        signal_sessions(engine, state, &apps, true).await?;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    set_allow_connections(engine, &state.name, false).await?;
    Ok(guard)
}

/// Opens a drained database again.
pub(crate) async fn resume(engine: &PostgresEngine, name: &str) -> Result<(), EngineError> {
    set_allow_connections(engine, name, true).await
}

/// Grants (or revokes) `ruum_dbhost` the memberships of a hand-over: `INHERIT` in the old
/// owner, `INHERIT` and `SET` in the new owner (`REASSIGN OWNED` gives a function, a type or
/// another object that is not a table to the new owner only with `SET` in it).
async fn membership(
    engine: &PostgresEngine,
    old_owner: &str,
    new_owner: &str,
    grant: bool,
) -> Result<(), EngineError> {
    let (old_owner, new_owner) = (ident(old_owner), ident(new_owner));
    let sql = if grant {
        format!(
            "grant {old_owner} to ruum_dbhost with inherit true, set false;\n\
             grant {new_owner} to ruum_dbhost with inherit true, set true"
        )
    } else {
        format!("revoke {old_owner}, {new_owner} from ruum_dbhost")
    };
    let mut admin = engine.admin().await?;
    run(&mut admin, "change the hand-over membership", sql).await
}

/// Revokes every right of the old roles in the copy (in the caller's transaction, with
/// `ruum_dbhost` holding the privileges of the new owner).
pub(crate) async fn revoke_old_rights(
    conn: &mut PgConnection,
    old: &[EngineRole],
) -> Result<(), EngineError> {
    let names: Vec<String> = old.iter().map(|r| r.role_name.clone()).collect();
    let statements = sqlx::query(
        "with old as (select oid, rolname from pg_catalog.pg_roles where rolname = any($1::text[]))
         select pg_catalog.format('revoke all on table %s from %I cascade', c.oid::pg_catalog.regclass, o.rolname)
           from pg_catalog.pg_class c, pg_catalog.aclexplode(c.relacl) a, old o
          where a.grantee = o.oid and c.relkind in ('r', 'p', 'v', 'm', 'f')
         union
         select pg_catalog.format('revoke all on sequence %s from %I cascade', c.oid::pg_catalog.regclass, o.rolname)
           from pg_catalog.pg_class c, pg_catalog.aclexplode(c.relacl) a, old o
          where a.grantee = o.oid and c.relkind = 'S'
         union
         select pg_catalog.format('revoke all (%I) on table %s from %I cascade', t.attname, t.attrelid::pg_catalog.regclass, o.rolname)
           from pg_catalog.pg_attribute t, pg_catalog.aclexplode(t.attacl) a, old o
          where a.grantee = o.oid
         union
         select pg_catalog.format('revoke all on function %s from %I cascade', p.oid::pg_catalog.regprocedure, o.rolname)
           from pg_catalog.pg_proc p, pg_catalog.aclexplode(p.proacl) a, old o
          where a.grantee = o.oid and p.prokind <> 'p'
         union
         select pg_catalog.format('revoke all on procedure %s from %I cascade', p.oid::pg_catalog.regprocedure, o.rolname)
           from pg_catalog.pg_proc p, pg_catalog.aclexplode(p.proacl) a, old o
          where a.grantee = o.oid and p.prokind = 'p'
         union
         select pg_catalog.format('revoke all on schema %I from %I cascade', n.nspname, o.rolname)
           from pg_catalog.pg_namespace n, pg_catalog.aclexplode(n.nspacl) a, old o
          where a.grantee = o.oid
         union
         select pg_catalog.format('revoke all on large object %s from %I cascade', l.oid, o.rolname)
           from pg_catalog.pg_largeobject_metadata l, pg_catalog.aclexplode(l.lomacl) a, old o
          where a.grantee = o.oid
         union
         select pg_catalog.format('revoke all on type %s from %I cascade', t.oid::pg_catalog.regtype, o.rolname)
           from pg_catalog.pg_type t, pg_catalog.aclexplode(t.typacl) a, old o
          where a.grantee = o.oid
         union
         select pg_catalog.format('alter default privileges for role %I%s revoke all on %s from %I',
                  r.rolname,
                  case when d.defaclnamespace = 0 then '' else pg_catalog.format(' in schema %I', n.nspname) end,
                  case d.defaclobjtype when 'r' then 'tables' when 'S' then 'sequences'
                    when 'f' then 'functions' when 'T' then 'types' when 'n' then 'schemas' end,
                  case when a.grantee = 0 then 'public' else (select rolname from pg_catalog.pg_roles where oid = a.grantee) end)
           from pg_catalog.pg_default_acl d
           join pg_catalog.pg_roles r on r.oid = d.defaclrole
           left join pg_catalog.pg_namespace n on n.oid = d.defaclnamespace,
                pg_catalog.aclexplode(d.defaclacl) a
          where r.rolname = any($1::text[]) or a.grantee in (select oid from old)",
    )
    .persistent(false)
    .bind(&names)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the rights of the source's roles", e))?;
    for row in statements {
        let sql: String = row.get(0);
        run(conn, "revoke a right of the source's roles", sql).await?;
    }
    Ok(())
}

/// Whether anything in the current database still depends on one of `roles`.
pub(crate) async fn leftover_dependencies(
    conn: &mut PgConnection,
    roles: &[EngineRole],
) -> Result<i64, EngineError> {
    let names: Vec<String> = roles.iter().map(|r| r.role_name.clone()).collect();
    let row = sqlx::query(
        "select count(*) from pg_catalog.pg_shdepend d
          where d.dbid = (select oid from pg_catalog.pg_database where datname = pg_catalog.current_database())
            and d.refclassid = 'pg_catalog.pg_authid'::pg_catalog.regclass
            and d.refobjid in (select oid from pg_catalog.pg_roles where rolname = any($1::text[]))",
    )
    .persistent(false)
    .bind(&names)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| internal("check the hand-over", e))?;
    Ok(row.get(0))
}

/// Drops the objects of the old `mask` in the copy (the key, the functions, the lens views).
async fn drop_old_mask_objects(conn: &mut PgConnection, old_mask: &str) -> Result<(), EngineError> {
    run(
        conn,
        "become the old mask",
        format!("set local role {}", ident(old_mask)),
    )
    .await?;
    lens::drop_views(conn).await?;
    run(
        conn,
        "drop the old key and functions",
        "drop function if exists ruum_mask.pseudonym_other(anyelement); \
         drop table if exists ruum_mask.key cascade"
            .to_string(),
    )
    .await?;
    let rows = sqlx::query(
        "select pg_catalog.format('drop function if exists %s cascade', p.oid::pg_catalog.regprocedure)
           from pg_catalog.pg_proc p where p.pronamespace = 'ruum_mask'::pg_catalog.regnamespace",
    )
    .persistent(false)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the old functions", e))?;
    for row in rows {
        let sql: String = row.get(0);
        run(conn, "drop an old function", sql).await?;
    }
    run(conn, "leave the old mask", "reset role".to_string()).await
}

/// What a hand-over does with the data.
enum Data<'a> {
    Keep,
    SchemaOnly(&'a MaskPlan),
    Masked(&'a MaskPlan, &'a PseudonymKey),
}

/// Hands a fresh copy (made from a template whose objects belong to `old`) over to `new_roles`,
/// masks or empties it, installs `key`, rebuilds the lens and opens it to its roles.
///
/// Three steps (review E-2, B-1): `ruum_dbhost` takes the objects over; then the copy's own
/// `owner` empties or masks the tables in a session of its own (the only step that runs tenant
/// code, such as checks, policies and index expressions); then `ruum_dbhost` installs the key and
/// builds the lens. No tenant code runs on a `ruum_dbhost` connection, so none runs with its
/// `CREATEROLE` and its `ADMIN` on the roles of other databases.
///
/// Steps 1 and 3 run no tenant code (re-review of E-2): they change ownership, rights and
/// `ruum_*` objects, and create views, which fires no trigger, rule or policy. An event trigger
/// would fire on that DDL with the rights of `ruum_dbhost`; only a superuser can make one, and
/// step 1 refuses a copy that holds an enabled one before its first DDL statement
/// ([`refuse_event_triggers`], review FU-1-2 of Kimi). They write only tables of `ruum_*`, which no tenant role owns; and their
/// queries resolve names in `pg_catalog` only, since every `ruum_dbhost` session has the
/// `search_path` [`super::DBHOST_SEARCH_PATH`]. Before that fix, the `= 0` of
/// `revoke_old_rights` (step 1) and the `!~` of the catalog (step 3) picked a tenant's
/// operators in `public`. Step 1 also holds `INHERIT` in the old and the new owner, which
/// `REASSIGN OWNED` needs; the rights of the owners reach no other database.
async fn hand_over(
    engine: &PostgresEngine,
    name: &str,
    old: &[EngineRole],
    new: &NewDatabase,
    new_roles: &[EngineRole],
    data: Data<'_>,
    key: &PseudonymKey,
) -> Result<Vec<String>, EngineError> {
    let role = |roles: &[EngineRole], kind: RoleKind| {
        roles
            .iter()
            .find(|r| r.kind == kind)
            .map(|r| r.role_name.clone())
            .expect("a role of every kind")
    };
    let old_owner = role(old, RoleKind::Owner);
    let new_owner = role(new_roles, RoleKind::Owner);
    let old_mask = role(old, RoleKind::Mask);
    let new_mask = role(new_roles, RoleKind::Mask);
    let masked = matches!(data, Data::Masked(..));
    // A masked copy is masked with the source's key; the copy's key comes in step 3
    // (decision 0004-25).
    let first_key = match &data {
        Data::Masked(_, source_key) => *source_key,
        _ => key,
    };
    setup::create_roles(engine, new_roles).await?;
    // 1. ruum_dbhost takes the objects over. The memberships last for this step only; no other
    // step of the engine changes ruum_dbhost's memberships meanwhile.
    let membership_held = engine.membership.lock().await;
    membership(engine, &old_owner, &new_owner, true).await?;
    // `ruum_dbhost` needs SET on the old mask: it has it (decision 0004-34 a).
    let mut conn = engine.dbhost(name).await?;
    let result = async {
        run(&mut conn, "begin", "begin".to_string()).await?;
        refuse_event_triggers(&mut conn).await?;
        drop_old_mask_objects(&mut conn, &old_mask).await?;
        // The schema rights first: a function or a type goes to a new owner only when that
        // owner may create in its schema.
        run(&mut conn, "grant the schemas", setup::grants_sql(new_roles)).await?;
        run(
            &mut conn,
            "reassign the tables",
            format!(
                "reassign owned by {} to {}",
                ident(&old_owner),
                ident(&new_owner)
            ),
        )
        .await?;
        // Copies never carry app grants (card D-5): every other role that the copy depends on
        // (the source's app roles, any role a grant of the source named) leaves it, with what
        // it owns (to the new owner). Before the old roles' rights: a default privilege that an
        // app role made for itself may name an old role, and only a holder of the app role's
        // privileges may change it.
        let keep: Vec<String> = old
            .iter()
            .chain(new_roles)
            .map(|r| r.role_name.clone())
            .collect();
        let foreign = app_roles::foreign_roles(&mut conn, &keep).await?;
        app_roles::strip_in_tx(&mut conn, &new_owner, true, &foreign).await?;
        revoke_old_rights(&mut conn, old).await?;
        let left = leftover_dependencies(&mut conn, old).await?;
        if left > 0 {
            return Err(EngineError::Internal(format!(
                "{left} objects of the copy still depend on the source's roles"
            )));
        }
        setup::write_meta(&mut conn, new.tenant_id, new.node_id, new_roles).await?;
        app_roles::forget_access(&mut conn).await?;
        let mask = ident(&new_mask);
        run(
            &mut conn,
            "grant the tables",
            format!(
                "grant select, insert, update, delete on all tables in schema public to {mask};\n\
                 grant select on all tables in schema public to {sr};\n\
                 grant usage, select on all sequences in schema public to {mask}, {w}, {mw};\n{}{}",
                setup::default_privileges_sql(new_roles, Some(&new_owner)),
                app_roles::routine_grants_sql(
                    &app_roles::ROUTINE_KINDS.map(|k| role(new_roles, k))
                ),
                sr = ident(&role(new_roles, RoleKind::SecretRead)),
                w = ident(&role(new_roles, RoleKind::Write)),
                mw = ident(&role(new_roles, RoleKind::MaskedWrite)),
            ),
        )
        .await?;
        setup::install_functions(&mut conn, new_roles, first_key).await?;
        run(&mut conn, "commit", "commit".to_string()).await
    }
    .await;
    let _ = conn.close().await;
    let revoked = membership(engine, &old_owner, &new_owner, false).await;
    drop(membership_held);
    result?;
    revoked?;
    // 2. The copy's owner empties or masks its tables, in a session of its own.
    let mut masked_out = MaskOutcome::default();
    if !matches!(data, Data::Keep) {
        let owner = new_roles
            .iter()
            .find(|r| r.kind == RoleKind::Owner)
            .cloned()
            .expect("an owner role");
        setup::grant_connect(engine, name, std::slice::from_ref(&owner)).await?;
        masked_out = change_data(engine, name, new, new_roles, &data).await?;
    }
    // 3. ruum_dbhost makes the objects of mask again with the copy's key and builds the lens.
    // It refuses the copy when tenant code of step 2 left an object that depends on an object
    // of the lens schemas (review-masking-1 F2).
    let mut conn = engine.dbhost(name).await?;
    let result = async {
        run(&mut conn, "begin", "begin".to_string()).await?;
        if masked {
            drop_copy_entry_points(&mut conn).await?;
        }
        setup::rebuild_lens(&mut conn, new_roles, key).await?;
        // The copy took the rights of its source; the old owner's grant went in step 1.
        setup::check_volatile_revoked(&mut conn, new_roles).await?;
        run(&mut conn, "commit", "commit".to_string()).await
    }
    .await;
    let _ = conn.close().await;
    result?;
    // 4. The copy's owner fills the materialized views that step 2 made again and analyzes the
    // masked tables, now that the `ruum_copy` functions (the pseudonyms of the SOURCE key) are
    // gone (Kimi re-check of D-3b; review-d3b required change 1).
    if !masked_out.refresh.is_empty() || masked_out.analyze.is_some() {
        finish_masking(engine, name, new, new_roles, &masked_out).await?;
    }
    setup::grant_connect(engine, name, new_roles).await?;
    Ok(masked_out.left_out)
}

/// What a masked copy's step 2 hands on ([`mask_columns`]).
#[derive(Default)]
struct MaskOutcome {
    /// The keys and foreign keys left out (`table.name`), for [`CreatedDatabase::left_out`].
    left_out: Vec<String>,
    /// The materialized views made again unpopulated, in the order they can be filled.
    refresh: Vec<String>,
    /// The masked tables (a list for `ANALYZE`), analyzed in step 4.
    analyze: Option<String>,
}

/// Step 4 of a masked copy, in a session of the copy's `owner`: fills each materialized view
/// that the masking made again (`refresh`), from the masked tables, and analyzes the masked
/// tables (`analyze`). A view whose query fails stays unpopulated; it never holds a value of the
/// source. This runs after step 3 has dropped the `ruum_copy` entry points, so tenant code in a
/// view's query or in an index of it (Kimi re-check of D-3b), or in an extended-statistics
/// expression that `ANALYZE` evaluates (review-d3b required change 1), can no longer compute
/// pseudonyms of the source's key (a dictionary attack on the masked values).
async fn finish_masking(
    engine: &PostgresEngine,
    name: &str,
    new: &NewDatabase,
    new_roles: &[EngineRole],
    masked: &MaskOutcome,
) -> Result<(), EngineError> {
    let state = DbState::new(
        name.to_string(),
        Meta {
            tenant_id: new.tenant_id,
            node_id: new.node_id,
            roles: new_roles.to_vec(),
        },
    );
    let (mut conn, _) = engine.pool(&state, RoleKind::Owner).open(engine).await?;
    let result = async {
        run(&mut conn, "begin", "begin".to_string()).await?;
        for view in &masked.refresh {
            build_again(
                &mut conn,
                "fill a materialized view again",
                format!("refresh materialized view {view}"),
            )
            .await?;
        }
        // The statistics of the masked tables (review FU-1 required change 2): the `ALTER
        // COLUMN TYPE` of step 2 removed the source's `most_common_vals` and `histogram_bounds`
        // of each masked column from `pg_statistic` and `pg_statistic_ext_data`, which
        // `pg_stats` shows to the copy's owner. `ANALYZE` computes them again from the masked
        // rows.
        if let Some(list) = &masked.analyze {
            run(
                &mut conn,
                "analyze the masked tables",
                format!("analyze {list}"),
            )
            .await?;
        }
        run(&mut conn, "commit", "commit".to_string()).await
    }
    .await;
    let _ = conn.close().await;
    result
}

/// Refuses a copy that holds an enabled event trigger (review FU-1-2 of Kimi). The hand-over
/// runs DDL as `ruum_dbhost` (`DROP`, `REASSIGN OWNED`, `GRANT`, `CREATE VIEW`), and an event
/// trigger fires on DDL with the rights of the role that runs it. A tenant cannot make an event
/// trigger (Postgres lets only a superuser make one, and `ruum_dbhost` is none), so this is
/// a second line: the copy fails closed instead of running such a function with
/// `CREATEROLE` and `ADMIN` on the roles of other databases.
async fn refuse_event_triggers(conn: &mut PgConnection) -> Result<(), EngineError> {
    let names: String = sqlx::query_scalar(
        "select coalesce(pg_catalog.string_agg(pg_catalog.quote_ident(e.evtname::pg_catalog.text),
                                               ', ' order by e.evtname), '')
           from pg_catalog.pg_event_trigger e
          where e.evtenabled operator(pg_catalog.<>) 'D'::pg_catalog.\"char\"",
    )
    .persistent(false)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| internal("list the event triggers", e))?;
    if names.is_empty() {
        return Ok(());
    }
    Err(EngineError::Unsupported(format!(
        "the database has an enabled event trigger ({names}), which would fire on the DDL of the \
         copy's hand-over; a superuser must disable or drop it first"
    )))
}

/// The schema of the entry points of step 2 of a masked copy (backlog 2026-11-09 S-9). It holds
/// no relation: only the wrappers of the pseudonym functions.
pub(crate) const COPY_SCHEMA: &str = "ruum_copy";

/// Lets the copy's `owner` compute pseudonyms for the length of the masking, without any right
/// on `ruum_mask` (backlog 2026-11-09 S-9, review-masking-1 F2, the "better" option): `mask`
/// makes one `SECURITY DEFINER` wrapper per pseudonym function (`pseudonym` for each type,
/// `pseudonym_other`) in the schema [`COPY_SCHEMA`], which holds no relation, and the owner gets
/// `USAGE` on that schema and `EXECUTE` on the wrappers only. Tenant code that runs in step 2 as
/// the owner can so neither name `ruum_mask.key` nor any other object of `ruum_mask`; an object
/// it makes over a wrapper makes step 3 refuse the copy ([`drop_copy_entry_points`]). A wrapper
/// answers in the transaction `masking_xid` only ([`open_source_key`]).
async fn make_copy_entry_points(
    conn: &mut PgConnection,
    mask: &str,
    owner: &str,
    masking_xid: &str,
) -> Result<(), EngineError> {
    let (mask_id, owner_id) = (ident(mask), ident(owner));
    run(
        conn,
        "make the schema of the copy's entry points",
        format!(
            "create schema {COPY_SCHEMA};\n\
             revoke all on schema {COPY_SCHEMA} from public;\n\
             grant usage, create on schema {COPY_SCHEMA} to {mask_id};"
        ),
    )
    .await?;
    run(conn, "become mask", format!("set local role {mask_id}")).await?;
    let rows = sqlx::query(
        "select p.proname::text, pg_catalog.pg_get_function_identity_arguments(p.oid)
           from pg_catalog.pg_proc p
          where p.pronamespace = 'ruum_mask'::pg_catalog.regnamespace
            and p.proname in ('pseudonym', 'pseudonym_other')
          order by 1, 2",
    )
    .persistent(false)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the pseudonym functions", e))?;
    if rows.is_empty() {
        return Err(EngineError::Internal(
            "the copy has no pseudonym functions".to_string(),
        ));
    }
    for row in rows {
        let (name, args): (String, String) = (row.get(0), row.get(1));
        // `args` is `v <type>` (one argument), as `lens::functions_sql` makes them.
        run(
            conn,
            "make an entry point of the copy",
            format!(
                "create function {COPY_SCHEMA}.{name}({args}) returns text language sql stable strict \
                   security definer set search_path = pg_catalog, pg_temp \
                   as $f$ select case when pg_catalog.pg_current_xact_id_if_assigned() operator(pg_catalog.=) '{masking_xid}'::pg_catalog.xid8 \
                     then ruum_mask.{name}($1) end $f$;\n\
                 revoke all on function {COPY_SCHEMA}.{name}({args}) from public;\n\
                 grant execute on function {COPY_SCHEMA}.{name}({args}) to {owner_id};"
            ),
        )
        .await?;
    }
    run(conn, "leave mask", "reset role".to_string()).await?;
    run(
        conn,
        "open the entry points to the copy's owner",
        format!(
            "revoke create on schema {COPY_SCHEMA} from {mask_id};\n\
             grant usage on schema {COPY_SCHEMA} to {owner_id};"
        ),
    )
    .await
}

/// Step 3 of a masked copy: refuses the copy when tenant code of step 2 left an object that
/// depends on an entry point or on another object of the lens schemas, then drops the schema of
/// the entry points (nothing of the tenant goes with it).
async fn drop_copy_entry_points(conn: &mut PgConnection) -> Result<(), EngineError> {
    let foreign = setup::foreign_lens_dependents(conn).await?;
    if !foreign.is_empty() {
        return Err(EngineError::Internal(format!(
            "objects outside the Ruum schemas depend on the lens schemas: {}",
            foreign.join("; ")
        )));
    }
    run(
        conn,
        "drop the schema of the copy's entry points",
        format!("drop schema if exists {COPY_SCHEMA} cascade"),
    )
    .await
}

/// Opens the entry points of the source's key to the transaction of `conn` alone (backlog S-94).
/// The `UPDATE`s of the masking count as changes, so an autovacuum worker can `ANALYZE` a table
/// between the commit of step 2 and step 3. It evaluates index and statistics expressions as the
/// owner, who may still call the wrappers then: with tenant code there, that would be an oracle of
/// the source's pseudonyms. So `ruum_dbhost` makes the wrappers only now, for the ID of this
/// transaction, and they answer `NULL` in every other one. A step 2 that fails ends in
/// [`setup::discard`], which drops the copy with them (one that cannot be dropped stays in the
/// registry of the source, and the sweep drops it later); each copy is a new database, so a second try
/// meets no wrapper of the first.
///
/// The pseudonym of a fixed text is asked before a row changes: a wrapper that does not answer
/// here would write `NULL` over every personal value, so it fails the copy instead.
async fn open_source_key(
    engine: &PostgresEngine,
    name: &str,
    state: &DbState,
    conn: &mut PgConnection,
) -> Result<(), EngineError> {
    let xid: String = sqlx::query_scalar("select pg_catalog.pg_current_xact_id()::pg_catalog.text")
        .persistent(false)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| internal("identify the masking transaction", e))?;
    #[cfg(test)]
    let xid = match engine.wrong_masking_transaction.load(Ordering::SeqCst) {
        true => "3".to_string(),
        false => xid,
    };
    let mut host = engine.dbhost(name).await?;
    let made = async {
        run(&mut host, "begin", "begin".to_string()).await?;
        make_copy_entry_points(
            &mut host,
            state.meta.role(RoleKind::Mask),
            state.meta.role(RoleKind::Owner),
            &xid,
        )
        .await?;
        run(&mut host, "commit", "commit".to_string()).await
    }
    .await;
    let _ = host.close().await;
    made?;
    let answers: bool =
        sqlx::query_scalar("select ruum_copy.pseudonym('ruum'::pg_catalog.text) is not null")
            .persistent(false)
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| internal("ask an entry point of the copy", e))?;
    match answers {
        true => Ok(()),
        false => Err(EngineError::Internal(
            "the entry points of the copy do not answer its masking".to_string(),
        )),
    }
}

/// Step 2 of a hand-over, in a session of the copy's `owner` (it owns every table and holds
/// none of `ruum_dbhost`'s rights): parks the tenant's triggers, rules and forced row-level
/// security, empties or masks the tables, and puts the tenant code back as it was. Returns what
/// a masked copy left out and the materialized views it made again ([`mask_columns`]).
async fn change_data(
    engine: &PostgresEngine,
    name: &str,
    new: &NewDatabase,
    new_roles: &[EngineRole],
    data: &Data<'_>,
) -> Result<MaskOutcome, EngineError> {
    let state = DbState::new(
        name.to_string(),
        Meta {
            tenant_id: new.tenant_id,
            node_id: new.node_id,
            roles: new_roles.to_vec(),
        },
    );
    let (mut conn, _) = engine.pool(&state, RoleKind::Owner).open(engine).await?;
    let result = async {
        run(
            &mut conn,
            "begin",
            "begin isolation level read committed".to_string(),
        )
        .await?;
        if matches!(data, Data::Masked(..)) {
            open_source_key(engine, name, &state, &mut conn).await?;
        }
        let parked = park_tenant_code(&mut conn).await?;
        if !matches!(data, Data::Keep) {
            refuse_foreign_data(&mut conn).await?;
        }
        let out = match data {
            Data::Keep => MaskOutcome::default(),
            Data::SchemaOnly(plan) => {
                // The columns are those of the plan, or the secret defaults could be missed
                // (Kimi re-check of the D-3b fixes, N3).
                check_planned_from(&mut conn, plan).await?;
                empty_tables(&mut conn).await?;
                drop_secret_defaults(&mut conn, plan).await?;
                drop_domain_defaults(&mut conn, plan).await?;
                clear_missing_values(&mut conn, None).await?;
                clear_statistics(&mut conn).await?;
                MaskOutcome::default()
            }
            Data::Masked(plan, _) => mask_columns(&mut conn, plan).await?,
        };
        if !matches!(data, Data::Keep) {
            scrub_outside_the_tables(&mut conn).await?;
            drop_view_defaults(&mut conn).await?;
        }
        for sql in parked {
            run(&mut conn, "put the tenant code back", sql).await?;
        }
        #[cfg(test)]
        if let Some(sql) = step_2_probe::take(new.node_id) {
            run(&mut conn, "run the test probe of step 2", sql).await?;
        }
        run(&mut conn, "commit", "commit".to_string()).await?;
        Ok(out)
    }
    .await;
    let _ = conn.close().await;
    result
}

/// Disables every enabled trigger and rule of the current user's tables and lifts forced
/// row-level security, so the owner's data change reaches every row and no `DO INSTEAD` rule or
/// trigger skips one. Returns the statements that put each one back in its old state (`ENABLE`,
/// `ENABLE REPLICA` or `ENABLE ALWAYS`): the triggers of partitioned tables before the clones
/// on their partitions, so a clone keeps its own state.
async fn park_tenant_code(conn: &mut PgConnection) -> Result<Vec<String>, EngineError> {
    let rows = sqlx::query(
        "with mine as (
           select c.oid, c.relforcerowsecurity from pg_catalog.pg_class c
            where c.relowner = (select oid from pg_catalog.pg_roles where rolname = current_user)
              and c.relkind in ('r', 'p'))
         select case when t.tgparentid = 0 then 0 else 1 end as ord,
                pg_catalog.format('alter table %s disable trigger %I',
                  t.tgrelid::pg_catalog.regclass, t.tgname) as park,
                pg_catalog.format('alter table %s %s trigger %I', t.tgrelid::pg_catalog.regclass,
                  case t.tgenabled when 'R' then 'enable replica' when 'A' then 'enable always'
                    else 'enable' end, t.tgname) as back
           from pg_catalog.pg_trigger t join mine m on m.oid = t.tgrelid
          where not t.tgisinternal and t.tgenabled <> 'D'
         union all
         select 2,
                pg_catalog.format('alter table %s disable rule %I',
                  r.ev_class::pg_catalog.regclass, r.rulename),
                pg_catalog.format('alter table %s %s rule %I', r.ev_class::pg_catalog.regclass,
                  case r.ev_enabled when 'R' then 'enable replica' when 'A' then 'enable always'
                    else 'enable' end, r.rulename)
           from pg_catalog.pg_rewrite r join mine m on m.oid = r.ev_class
          where r.ev_enabled <> 'D' and r.rulename <> '_RETURN'
         union all
         select 3,
                pg_catalog.format('alter table %s no force row level security',
                  m.oid::pg_catalog.regclass),
                pg_catalog.format('alter table %s force row level security',
                  m.oid::pg_catalog.regclass)
           from mine m where m.relforcerowsecurity
         order by 1",
    )
    .persistent(false)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the triggers and rules", e))?;
    let mut back = Vec::with_capacity(rows.len());
    for row in rows {
        run(conn, "park the tenant code", row.get("park")).await?;
        back.push(row.get("back"));
    }
    Ok(back)
}

/// Empties every table of `public` (a `schema_only` copy).
async fn empty_tables(conn: &mut PgConnection) -> Result<(), EngineError> {
    let row = sqlx::query(
        "select pg_catalog.string_agg(c.oid::pg_catalog.regclass::text, ', ')
           from pg_catalog.pg_class c
          where c.relnamespace = 'public'::pg_catalog.regnamespace and c.relkind in ('r', 'p')",
    )
    .persistent(false)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| internal("list the tables", e))?;
    let tables: Option<String> = row.get(0);
    if let Some(tables) = tables {
        run(
            conn,
            "empty the tables",
            format!("truncate {tables} restart identity cascade"),
        )
        .await?;
    }
    let matviews = sqlx::query(
        "select pg_catalog.format('refresh materialized view %s with no data', c.oid::pg_catalog.regclass)
           from pg_catalog.pg_class c
          where c.relnamespace = 'public'::pg_catalog.regnamespace and c.relkind = 'm'",
    )
    .persistent(false)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the materialized views", e))?;
    for row in matviews {
        run(conn, "empty a materialized view", row.get(0)).await?;
    }
    Ok(())
}

/// Sets the `search_path` of the step-2 transaction to `pg_catalog, pg_temp` and returns the
/// one it had, for [`leave_catalog_path`]. The statements of the copy's own cleanup
/// ([`refuse_foreign_data`], [`clear_statistics`], [`scrub_outside_the_tables`]) then resolve
/// no name, function or operator in `public`: an operator of the tenant that matches the
/// argument types better than a built-in one would otherwise run as the owner, while a masked
/// copy's owner may still call the `ruum_copy` pseudonym functions of the SOURCE key.
pub(super) async fn enter_catalog_path(conn: &mut PgConnection) -> Result<String, EngineError> {
    let old: String = sqlx::query_scalar("select pg_catalog.current_setting('search_path')")
        .persistent(false)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| internal("read the search path", e))?;
    run(
        conn,
        "search only pg_catalog",
        "set local search_path = pg_catalog, pg_temp".to_string(),
    )
    .await?;
    Ok(old)
}

/// Puts back the `search_path` that [`enter_catalog_path`] returned.
pub(super) async fn leave_catalog_path(
    conn: &mut PgConnection,
    old: &str,
) -> Result<(), EngineError> {
    sqlx::query("select pg_catalog.set_config('search_path', $1, true)")
        .persistent(false)
        .bind(old)
        .execute(&mut *conn)
        .await
        .map_err(|e| internal("put the search path back", e))?;
    Ok(())
}

/// Drops the defaults of the `secret` columns of `plan` in a `schema_only` copy (Kimi review of
/// D-3b on `main`, finding 1): a secret default is a real value in the catalog, and new rows of
/// the copy would get it. A generated column keeps its expression.
async fn drop_secret_defaults(conn: &mut PgConnection, plan: &MaskPlan) -> Result<(), EngineError> {
    let (tables, columns): (Vec<String>, Vec<String>) = plan
        .columns
        .iter()
        .filter(|(c, how)| c.schema == "public" && *how == MaskAs::Null)
        .map(|(c, _)| (format!("public.{}", ident(&c.table)), c.column.clone()))
        .unzip();
    if tables.is_empty() {
        return Ok(());
    }
    let old = enter_catalog_path(conn).await?;
    let rows = sqlx::query(
        "select format('alter table %s alter column %I drop default', a.attrelid::regclass, a.attname)
           from rows from (unnest($1::text[]), unnest($2::text[])) as m(t, c)
           join pg_attribute a on a.attrelid = to_regclass(m.t) and a.attname = m.c
            and a.attnum > 0 and not a.attisdropped and a.attgenerated = ''
           join pg_attrdef d on d.adrelid = a.attrelid and d.adnum = a.attnum
          order by 1",
    )
    .persistent(false)
    .bind(&tables)
    .bind(&columns)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the defaults of the secret columns", e))?;
    for row in rows {
        run(conn, "drop the default of a secret column", row.get(0)).await?;
    }
    leave_catalog_path(conn, &old).await
}

/// The default of a domain is the default of each column of that type without one of its own. So the
/// domains of the columns of `plan` (also a domain over a domain) lose theirs, for every column that
/// uses them, and so does a domain that no column of a table uses: it can be left from a column that
/// is gone. The domains of an extension belong to `ruum_dbhost` and hold no value of the tenant.
async fn drop_domain_defaults(conn: &mut PgConnection, plan: &MaskPlan) -> Result<(), EngineError> {
    let (tables, columns): (Vec<String>, Vec<String>) = plan
        .columns
        .iter()
        .map(|(c, _)| c)
        .filter(|c| c.schema == "public")
        .map(|c| (format!("public.{}", ident(&c.table)), c.column.clone()))
        .unzip();
    let old = enter_catalog_path(conn).await?;
    let rows = sqlx::query(
        "with recursive used(oid, planned) as (
           select a.atttypid,
                  exists (select 1 from rows from (unnest($1::text[]), unnest($2::text[])) as m(t, c)
                           where a.attrelid = to_regclass(m.t) and a.attname = m.c)
             from pg_attribute a join pg_class c on c.oid = a.attrelid
            where c.relkind in ('r', 'p') and a.attnum > 0 and not a.attisdropped
           union
           select t.typbasetype, used.planned
             from pg_type t join used on t.oid = used.oid where t.typtype = 'd')
         select format('alter domain %s drop default', t.oid::regtype)
           from pg_type t
          where t.typtype = 'd' and t.typdefault is not null
            and t.typowner = (select oid from pg_roles where rolname = current_user)
            and not exists (select 1 from used
                             where used.oid = t.oid and not used.planned
                               and not exists (select 1 from used u where u.oid = t.oid and u.planned))
          order by 1",
    )
    .persistent(false)
    .bind(&tables)
    .bind(&columns)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the defaults of the domains", e))?;
    for row in rows {
        run(conn, "drop the default of a domain", row.get(0)).await?;
    }
    leave_catalog_path(conn, &old).await
}

/// A column of a view can have a default of its own (`ALTER VIEW ... ALTER COLUMN ... SET DEFAULT`). The
/// plan names the columns of tables only, and nothing checks that the views are still those of its
/// catalog. So every such default goes, whatever its class. A view that the copy makes again loses them
/// anyway ([`DependentView::make_again`]). Runs after that, for the views that stayed.
async fn drop_view_defaults(conn: &mut PgConnection) -> Result<(), EngineError> {
    let old = enter_catalog_path(conn).await?;
    let rows = sqlx::query(
        "select format('alter view %s alter column %I drop default', c.oid::regclass, a.attname)
           from pg_attrdef d
           join pg_class c on c.oid = d.adrelid and c.relkind = 'v'
           join pg_attribute a on a.attrelid = d.adrelid and a.attnum = d.adnum
          where c.relowner = (select oid from pg_roles where rolname = current_user)
          order by 1",
    )
    .persistent(false)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the defaults of the views", e))?;
    for row in rows {
        run(conn, "drop the default of a view", row.get(0)).await?;
    }
    leave_catalog_path(conn, &old).await
}

/// The catalog keeps the default that a column had when it was added to a table with rows
/// (`pg_attribute.attmissingval`), also after the default is gone and the table is empty (backlog
/// T-585). It goes for every column of a table that Postgres writes anew. So each such table gets a
/// column that has another value for each row, which makes Postgres write it, and loses it again.
/// Nothing that reads the table (a view, a policy, a key) is in the way. A partition gets its columns
/// from its topmost parent only. A table that cannot be written anew (another table has a column of
/// its row type) refuses the copy, with its name.
///
/// `only`: the columns that count (table and number), for a masked copy, each with the column of that
/// name in every partition and every table that inherits: the plan can name the parent alone, and a
/// partitioned table has no such value itself. The tables have rows, so writing one runs its index
/// expressions: [`refuse_code_in_the_masking`] has checked those of the tables of masked columns and
/// of the tables below them, and of no others.
async fn clear_missing_values(
    conn: &mut PgConnection,
    only: Option<&[(i64, i16)]>,
) -> Result<(), EngineError> {
    const LEFT: &str = "
        with recursive counted(rel, name) as (
          select a.attrelid, a.attname
            from rows from (unnest($1::int8[]), unnest($2::int2[])) as o(rel, num)
            join pg_attribute a on a.attrelid::int8 = o.rel and a.attnum = o.num
          union
          select i.inhrelid, counted.name
            from pg_inherits i join counted on counted.rel = i.inhparent)
        select distinct c.oid::regclass::text,
               (case when c.relispartition then pg_partition_root(c.oid) else c.oid end)::regclass::text
          from pg_attribute a join pg_class c on c.oid = a.attrelid
         where a.atthasmissing and c.relkind in ('r', 'p')
           and c.relowner = (select oid from pg_roles where rolname = current_user)
           and ($1::int8[] is null
                or exists (select 1 from counted where counted.rel = a.attrelid and counted.name = a.attname))
         order by 1";
    let (rels, nums): (Option<Vec<i64>>, Option<Vec<i16>>) = match only {
        Some(only) => {
            let (rels, nums) = only.iter().copied().unzip();
            (Some(rels), Some(nums))
        }
        None => (None, None),
    };
    let old = enter_catalog_path(conn).await?;
    let mut last: Option<String> = None;
    loop {
        let next = sqlx::query(LEFT)
            .persistent(false)
            .bind(&rels)
            .bind(&nums)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| internal("list the tables with values of old defaults", e))?;
        let Some(next) = next else { break };
        let (table, root): (String, String) = (next.get(0), next.get(1));
        let refuse = |why: String| {
            EngineError::Unsupported(format!(
                "a masked or schema_only copy clears the old column defaults of {table}, and cannot: {why}"
            ))
        };
        if last.as_ref() == Some(&table) {
            return Err(refuse("they stay".to_string()));
        }
        let column = ident(&super::neutral_name("ruum_"));
        run(
            conn,
            "write a table anew",
            format!(
                "alter table {root} add column {column} uuid default gen_random_uuid();\n\
                 alter table {root} drop column {column}"
            ),
        )
        .await
        .map_err(|e| refuse(e.to_string()))?;
        last = Some(table);
    }
    leave_catalog_path(conn, &old).await
}

/// Refuses a `masked` or `schema_only` copy that holds a foreign table or a foreign server
/// (Kimi review of D-3b on `main`, finding 3). A foreign table reads rows outside the
/// database: the catalog gives it no columns to classify, so no plan masks it, and the copy's
/// app roles get `SELECT` on it. A server (with its user mappings) lets a migration of the copy
/// make such a table again. Neither belongs to the copy alone (a server's options and mappings
/// reach the same remote data as the source), so the copy changes neither and is refused:
/// copy with `full` data, or drop them first.
async fn refuse_foreign_data(conn: &mut PgConnection) -> Result<(), EngineError> {
    let old = enter_catalog_path(conn).await?;
    let names: String = sqlx::query_scalar(
        "select coalesce(string_agg(x, ', ' order by x), '') from (
           select format('foreign table %s', f.ftrelid::regclass) as x
             from pg_foreign_table f
           union all
           select format('foreign server %I', s.srvname) from pg_foreign_server s) o",
    )
    .persistent(false)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| internal("list the foreign tables and servers", e))?;
    leave_catalog_path(conn, &old).await?;
    if names.is_empty() {
        return Ok(());
    }
    Err(EngineError::Unsupported(format!(
        "a masked or schema_only copy holds no foreign data, and this database has {names}: \
         rows outside the database have no class; drop them first or copy with full data"
    )))
}

/// The statistics of a `schema_only` copy (Kimi review of D-3b on `main`, finding 5). A
/// `TEMPLATE` copy keeps the source's `pg_statistic` and `pg_statistic_ext_data` rows, and
/// `pg_stats` shows their `most_common_vals` and `histogram_bounds` to every role with `SELECT`
/// on the table (the copy's app roles, its `secret_read`). `TRUNCATE` keeps them, and
/// `ANALYZE` of a table with no row keeps them too. So, as the copy's owner, on the empty
/// tables:
///
/// - each extended statistics object is dropped and made again (with its statistics target);
/// - each column with statistics goes through `ALTER COLUMN TYPE` to its own type, which drops
///   its `pg_statistic` rows and builds its indexes again (so the statistics of index
///   expressions on it go too); the views that read it, and every materialized view, are
///   dropped first and made again after ([`dependent_views`]), unpopulated;
/// - an index that still has statistics and backs no constraint is dropped and made again.
///
/// The tables are empty, so nothing of this evaluates tenant code on a row. A column that a
/// policy, a generated column, a trigger's `WHEN`, a table's rule or a partition key reads
/// cannot change its type: then, and when any statistic is left at the end, the copy is
/// refused (`Unsupported`, with the names). A schema_only copy holds no value of the source in
/// its statistics, or it is not made.
async fn clear_statistics(conn: &mut PgConnection) -> Result<(), EngineError> {
    let old = enter_catalog_path(conn).await?;
    // The statistics targets of index columns (`ALTER INDEX ... ALTER COLUMN n SET STATISTICS`)
    // are not part of `pg_get_indexdef`: an index made again below (or by `ALTER COLUMN TYPE`)
    // gets them back by name at the end (Kimi re-check of the D-3b fixes, N2).
    let index_targets: Vec<String> = sqlx::query_scalar(
        "select format('alter index %I.%I alter column %s set statistics %s',
                       n.nspname, x.relname, a.attnum, a.attstattarget)
           from pg_attribute a
           join pg_class x on x.oid = a.attrelid and x.relkind in ('i', 'I')
           join pg_namespace n on n.oid = x.relnamespace
          where n.nspname = 'public' and a.attnum > 0
            and a.attstattarget is not null and a.attstattarget >= 0
          order by 1",
    )
    .persistent(false)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the statistics targets of the indexes", e))?;
    // 1. Extended statistics (`pg_statistic_ext_data` is readable only by a superuser, so
    // every object of the own schema is made again).
    let objects = sqlx::query(
        "select format('drop statistics %I.%I', n.nspname, x.stxname),
                pg_get_statisticsobjdef(x.oid),
                case when x.stxstattarget is not null and x.stxstattarget >= 0
                     then format('alter statistics %I.%I set statistics %s', n.nspname, x.stxname,
                                 x.stxstattarget) end
           from pg_statistic_ext x
           join pg_namespace n on n.oid = x.stxnamespace
          where n.nspname = 'public'
          order by x.oid",
    )
    .persistent(false)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the extended statistics", e))?;
    for row in objects {
        let (drop, make, target): (String, String, Option<String>) =
            (row.get(0), row.get(1), row.get(2));
        run(conn, "drop an extended statistics object", drop).await?;
        run(conn, "make an extended statistics object again", make).await?;
        if let Some(target) = target {
            run(conn, "set the statistics target again", target).await?;
        }
    }
    // 2. Columns with statistics (of tables; an inherited column goes with its parent's).
    let columns = sqlx::query(
        "select distinct c.relname::text, a.attname::text,
                format_type(a.atttypid, a.atttypmod)
                || case when a.attcollation <> 0 then ' collate ' || a.attcollation::regcollation::text
                        else '' end,
                a.attstattarget::int4
           from pg_stats s
           join pg_class c on c.relname = s.tablename and c.relnamespace = 'public'::regnamespace
           join pg_attribute a on a.attrelid = c.oid and a.attname = s.attname
          where s.schemaname = 'public' and c.relkind in ('r', 'p')
            and a.attnum > 0 and not a.attisdropped and a.attinhcount = 0
          order by 1, 2",
    )
    .persistent(false)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the columns with statistics", e))?;
    let mut found: Vec<(ColumnRef, String, Option<i32>)> = Vec::with_capacity(columns.len());
    for row in columns {
        found.push((
            ColumnRef {
                schema: "public".into(),
                table: row.get(0),
                column: row.get(1),
            },
            row.get(2),
            row.get(3),
        ));
    }
    let plan = MaskPlan {
        columns: found
            .iter()
            .map(|(c, _, _)| (c.clone(), MaskAs::Null))
            .collect(),
        planned_from: None,
    };
    let views = dependent_views(conn, &plan).await?;
    for v in views.iter().rev() {
        run(
            conn,
            "drop a view that reads a column with statistics",
            format!("drop {} {}", v.kind_word(), v.name),
        )
        .await
        .map_err(|e| v.refusal(e))?;
    }
    for (column, own_type, target) in &found {
        let (table, col) = (
            format!("public.{}", ident(&column.table)),
            ident(&column.column),
        );
        // The column's statistics target stays as it was.
        let target = match target {
            Some(n) if *n >= 0 => {
                format!(";\nalter table {table} alter column {col} set statistics {n}")
            }
            _ => String::new(),
        };
        run(
            conn,
            "clear the statistics of a column",
            format!("alter table {table} alter column {col} type {own_type}{target}"),
        )
        .await
        .map_err(|e| {
            EngineError::Unsupported(format!(
                "a schema_only copy clears the statistics of {}.{}, and cannot: {e}",
                column.table, column.column
            ))
        })?;
    }
    for v in &views {
        v.make_again(conn).await?;
    }
    // 3. Indexes that still have statistics (an expression over a column with no statistics
    // of its own) and back no constraint.
    let indexes = sqlx::query(
        "select distinct format('drop index %s', i.indexrelid::regclass), pg_get_indexdef(i.indexrelid)
           from pg_stats s
           join pg_class x on x.relname = s.tablename and x.relnamespace = 'public'::regnamespace
           join pg_index i on i.indexrelid = x.oid
          where s.schemaname = 'public' and x.relkind = 'i'
            and not exists (select 1 from pg_constraint k where k.conindid = i.indexrelid)",
    )
    .persistent(false)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the indexes with statistics", e))?;
    for row in indexes {
        let (drop, make): (String, String) = (row.get(0), row.get(1));
        run(conn, "drop an index with statistics", drop).await?;
        run(conn, "make an index again", make).await?;
    }
    for target in index_targets {
        run(
            conn,
            "set the statistics target of an index column again",
            target,
        )
        .await?;
    }
    // 4. Nothing is left, or the copy is refused.
    let left: String = sqlx::query_scalar(
        "select coalesce(string_agg(distinct x, ', '), '') from (
           select format('%I.%I', s.tablename, s.attname) as x from pg_stats s
            where s.schemaname = 'public'
           union all
           select format('statistics %I', e.statistics_name) from pg_stats_ext e
            where e.statistics_schemaname = 'public'
              and (e.n_distinct is not null or e.dependencies is not null
                   or e.most_common_vals is not null)
           union all
           select format('statistics %I', e.statistics_name) from pg_stats_ext_exprs e
            where e.statistics_schemaname = 'public'
              and (e.most_common_vals is not null or e.histogram_bounds is not null)) o",
    )
    .persistent(false)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| internal("check the statistics", e))?;
    leave_catalog_path(conn, &old).await?;
    if left.is_empty() {
        return Ok(());
    }
    Err(EngineError::Unsupported(format!(
        "a schema_only copy keeps no statistics of the source, and cannot clear these: {left}"
    )))
}

/// What a `masked` or `schema_only` copy clears outside its tables' rows (Kimi review of
/// D-3b on `main`, findings 1, 2 and 4), as the copy's owner at the end of step 2:
///
/// - **large objects**: every one is unlinked. A `TEMPLATE` copy holds them byte for byte, and
///   no plan masks them. A large object that the owner cannot unlink fails the copy.
/// - **sequences**: the state of every sequence (`last_value`, `is_called`) is the source's
///   and tells values that the masking removed (a personal ID column's highest value). Each one
///   is restarted; one owned by an integer column (`serial`, identity) is then set to the
///   highest value of that column in the copy (the lowest for a descending sequence; held
///   within the sequence's bounds), so new rows of the copy get new values. A
///   masked personal column is `text` in the copy, and a masked secret column holds no value,
///   so their sequences stay restarted.
/// - **comments**: every comment on an object of the tenant is removed. A comment is free text
///   that no class covers. One that the owner cannot remove fails the copy.
async fn scrub_outside_the_tables(conn: &mut PgConnection) -> Result<(), EngineError> {
    let old = enter_catalog_path(conn).await?;
    // Large objects.
    run(
        conn,
        "unlink the large objects",
        "select count(lo_unlink(m.oid)) from pg_largeobject_metadata m".to_string(),
    )
    .await?;
    let left: i64 = sqlx::query_scalar("select count(*) from pg_largeobject_metadata")
        .persistent(false)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| internal("count the large objects", e))?;
    if left > 0 {
        return Err(EngineError::Internal(format!(
            "{left} large objects of the copy are left after the unlink"
        )));
    }
    // Sequences. int2, int4 and int8 are the OIDs 21, 23 and 20. A descending sequence takes
    // the column's lowest value, an ascending one its highest; the value is held within the
    // sequence's bounds, or `setval` would refuse the copy (a row put in by hand beyond them).
    let sequences = sqlx::query(
        "select format('alter sequence %s restart', s.seqrelid::regclass),
                case when a.attnum is not null and a.atttypid = any ('{20,21,23}'::oid[])
                     then format('select setval(%L::regclass, greatest(%L::int8, least(%L::int8, m))) \
                                    from (select %s(%I)::int8 as m from %s) x where m is not null',
                                 s.seqrelid::regclass::text, s.seqmin, s.seqmax,
                                 case when s.seqincrement < 0 then 'min' else 'max' end,
                                 a.attname, a.attrelid::regclass) end
           from pg_sequence s
           join pg_class c on c.oid = s.seqrelid
           join pg_namespace n on n.oid = c.relnamespace
           left join pg_depend d
             on d.classid = 'pg_class'::regclass and d.objid = s.seqrelid
            and d.refclassid = 'pg_class'::regclass and d.refobjsubid > 0
            and d.deptype in ('a', 'i')
           left join pg_attribute a
             on a.attrelid = d.refobjid and a.attnum = d.refobjsubid and not a.attisdropped
          where n.nspname !~ '^(ruum_|pg_)' and n.nspname <> 'information_schema'
          order by s.seqrelid",
    )
    .persistent(false)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the sequences", e))?;
    for row in sequences {
        let (restart, highest): (String, Option<String>) = (row.get(0), row.get(1));
        run(conn, "restart a sequence", restart).await?;
        if let Some(highest) = highest {
            run(conn, "set a sequence to the copy's highest value", highest).await?;
        }
    }
    // Comments on the owner's objects.
    let comments = sqlx::query(
        "with me as (select oid from pg_roles where rolname = current_user)
         select o.s from (
           select format('comment on %s %s is null',
                    case c.relkind when 'v' then 'view' when 'm' then 'materialized view'
                      when 'f' then 'foreign table' when 'i' then 'index' when 'I' then 'index'
                      when 'S' then 'sequence' when 'c' then 'type' else 'table' end,
                    c.oid::regclass) as s, c.relowner as owner
             from pg_description d join pg_class c on c.oid = d.objoid
            where d.classoid = 'pg_class'::regclass and d.objsubid = 0
           union all
           select format('comment on column %s.%I is null', c.oid::regclass, a.attname), c.relowner
             from pg_description d join pg_class c on c.oid = d.objoid
             join pg_attribute a on a.attrelid = c.oid and a.attnum = d.objsubid
            where d.classoid = 'pg_class'::regclass and d.objsubid > 0
           union all
           select format('comment on %s %s is null',
                    case p.prokind when 'p' then 'procedure' when 'a' then 'aggregate'
                      else 'function' end, p.oid::regprocedure), p.proowner
             from pg_description d join pg_proc p on p.oid = d.objoid
            where d.classoid = 'pg_proc'::regclass
           union all
           select format('comment on %s %s is null',
                    case t.typtype when 'd' then 'domain' else 'type' end, t.oid::regtype), t.typowner
             from pg_description d join pg_type t on t.oid = d.objoid
            where d.classoid = 'pg_type'::regclass
           union all
           select case when k.conrelid <> 0
                       then format('comment on constraint %I on %s is null', k.conname, k.conrelid::regclass)
                       else format('comment on constraint %I on domain %s is null', k.conname,
                                   k.contypid::regtype) end,
                  coalesce((select r.relowner from pg_class r where r.oid = k.conrelid),
                           (select t.typowner from pg_type t where t.oid = k.contypid))
             from pg_description d join pg_constraint k on k.oid = d.objoid
            where d.classoid = 'pg_constraint'::regclass
           union all
           select format('comment on trigger %I on %s is null', g.tgname, g.tgrelid::regclass),
                  (select r.relowner from pg_class r where r.oid = g.tgrelid)
             from pg_description d join pg_trigger g on g.oid = d.objoid
            where d.classoid = 'pg_trigger'::regclass
           union all
           select format('comment on policy %I on %s is null', y.polname, y.polrelid::regclass),
                  (select r.relowner from pg_class r where r.oid = y.polrelid)
             from pg_description d join pg_policy y on y.oid = d.objoid
            where d.classoid = 'pg_policy'::regclass
           union all
           select format('comment on rule %I on %s is null', w.rulename, w.ev_class::regclass),
                  (select r.relowner from pg_class r where r.oid = w.ev_class)
             from pg_description d join pg_rewrite w on w.oid = d.objoid
            where d.classoid = 'pg_rewrite'::regclass
           union all
           select format('comment on statistics %I.%I is null', n.nspname, x.stxname), x.stxowner
             from pg_description d join pg_statistic_ext x on x.oid = d.objoid
             join pg_namespace n on n.oid = x.stxnamespace
            where d.classoid = 'pg_statistic_ext'::regclass) o
          where o.owner = (select oid from me)
          order by 1",
    )
    .persistent(false)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the comments", e))?;
    for row in comments {
        run(conn, "remove a comment", row.get(0)).await?;
    }
    // Any comment left on an object of the tenant (not a built-in object, not an extension or
    // a member of one, not in a Ruum schema) fails the copy.
    let left: String = sqlx::query_scalar(
        "select coalesce(string_agg(x, ', ' order by x), '') from (
           select pg_describe_object(d.classoid, d.objoid, d.objsubid) as x
             from pg_description d, pg_identify_object(d.classoid, d.objoid, d.objsubid) i
            where d.objoid >= 16384::oid
              and d.classoid <> 'pg_extension'::regclass
              and not exists (select 1 from pg_depend e
                               where e.classid = d.classoid and e.objid = d.objoid
                                 and e.deptype = 'e')
              and coalesce(i.schema, i.name) !~ '^ruum_') o",
    )
    .persistent(false)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| internal("check the comments", e))?;
    leave_catalog_path(conn, &old).await?;
    if !left.is_empty() {
        return Err(EngineError::Unsupported(format!(
            "a masked or schema_only copy keeps no comment (no class covers their text), and \
             cannot remove these: {left}"
        )));
    }
    Ok(())
}

/// Masks the columns of the plan in a copy (decision 0004-25, 0004-17): a `personal` column
/// becomes `text` holding its pseudonym under the key installed now (the source's), a `secret`
/// column keeps its type and holds `NULL` for a non-empty value (its `NOT NULL` dropped).
/// Checks that read a masked column are dropped; foreign keys on masked columns are dropped and
/// built again, and one that cannot be built again (its other side is not masked the same way)
/// is left out. Runs in the `owner` session of [`change_data`], with the tenant's triggers and
/// rules parked; a secret column is checked to hold no value afterwards. Before any row
/// changes, the copy is refused when the masking would run other code of the tenant on rows in
/// clear ([`refuse_code_in_the_masking`]). A secret column of a type that is not a built-in
/// string type keeps no value at all (no cast of a tenant type runs to find an empty string).
///
/// Derived data goes too: every materialized view of the database's own schema is made again
/// from the masked tables ([`dependent_views`]). Every masked column goes through
/// `ALTER COLUMN TYPE`, which drops its `pg_statistic` rows and empties the extended statistics
/// on it, also for a statistics target of 0 and for a table with no row; then the masked tables
/// are analyzed again (in step 4, [`finish_masking`]), so the statistics hold values of the masked rows, not of the source
/// (review FU-1 required changes 1 and 2, second review required change 1). A `schema_only`
/// copy clears its statistics in [`clear_statistics`]. Limits: a column that a policy, a
/// generated column or a trigger's `WHEN` reads, and a column that a partition or an
/// inheritance child inherits, cannot change its type, so such a secret column fails the copy,
/// as a personal column already did.
async fn mask_columns(
    conn: &mut PgConnection,
    plan: &MaskPlan,
) -> Result<MaskOutcome, EngineError> {
    check_planned_from(conn, plan).await?;
    // No early return for a plan without columns (Kimi review of D-3b on `main`, finding 5):
    // the materialized views are made again in every masked copy, so none keeps rows of the
    // source (a stale fill can hold values the source's tables no longer have).
    let types = lens::pseudonym_types(conn).await?;
    // The views and materialized views of the tenant that read a masked column, also through
    // other views: dropped now and made again over the masked tables after (backlog 2026-11-09
    // S-8; a view blocks the `ALTER COLUMN TYPE` of a personal column).
    let views = dependent_views(conn, plan).await?;
    for v in views.iter().rev() {
        run(
            conn,
            "drop a view that reads a masked column",
            format!("drop {} {}", v.kind_word(), v.name),
        )
        .await
        .map_err(|e| v.refusal(e))?;
    }
    // Pass 1: find each masked column, and drop the foreign keys, the checks, the keys and the
    // unique indexes on it, before any row changes (decision 0004-17).
    let mut fks: Vec<(String, String, String, String)> = Vec::new();
    let mut keys: Vec<KeyToBuild> = Vec::new();
    let mut found: Vec<FoundColumn<'_>> = Vec::new();
    for (column, how) in &plan.columns {
        if column.schema != "public" {
            continue;
        }
        let table = format!("public.{}", ident(&column.table));
        let row = sqlx::query(
            "select a.attrelid::int8, a.attnum::int2,
                    pg_catalog.format_type(a.atttypid, a.atttypmod)
                    || case when a.attcollation operator(pg_catalog.<>) 0::pg_catalog.oid
                            then ' collate ' || a.attcollation::pg_catalog.regcollation::pg_catalog.text
                            else '' end,
                    coalesce((
                      with recursive b(oid) as (
                        select a.atttypid
                        union all
                        select t.typbasetype from pg_catalog.pg_type t
                          join b on t.oid operator(pg_catalog.=) b.oid
                         where t.typtype operator(pg_catalog.=) 'd'::pg_catalog.\"char\")
                      select t.oid operator(pg_catalog.<) 16384::pg_catalog.oid
                             and t.typcategory operator(pg_catalog.=) 'S'::pg_catalog.\"char\"
                        from b join pg_catalog.pg_type t on t.oid operator(pg_catalog.=) b.oid
                       where t.typtype operator(pg_catalog.<>) 'd'::pg_catalog.\"char\"
                       limit 1), false)
               from pg_catalog.pg_attribute a
              where a.attrelid operator(pg_catalog.=) pg_catalog.to_regclass($1)
                and a.attname operator(pg_catalog.=) $2::pg_catalog.name
                and a.attnum operator(pg_catalog.>) 0::pg_catalog.int2 and not a.attisdropped",
        )
        .persistent(false)
        .bind(&table)
        .bind(&column.column)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| internal("find a masked column", e))?;
        let Some(row) = row else { continue };
        let rel: i64 = row.get(0);
        let attnum: i16 = row.get(1);
        // Foreign keys from or to the column: drop now, build again after.
        for fk in sqlx::query(
            "select c.conname::text, c.conrelid::pg_catalog.regclass::text,
                    pg_catalog.pg_get_constraintdef(c.oid),
                    (select r.relname::text from pg_catalog.pg_class r where r.oid = c.conrelid)
               from pg_catalog.pg_constraint c
              where c.contype = 'f'
                and ((c.conrelid = $1::int8::pg_catalog.oid and $2::int2 = any(c.conkey))
                  or (c.confrelid = $1::int8::pg_catalog.oid and $2::int2 = any(c.confkey)))",
        )
        .persistent(false)
        .bind(rel)
        .bind(attnum)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| internal("list the foreign keys", e))?
        {
            let (name, on, def, rel_name): (String, String, String, String) =
                (fk.get(0), fk.get(1), fk.get(2), fk.get(3));
            run(
                conn,
                "drop a foreign key",
                format!(
                    "alter table {on} drop constraint if exists {}",
                    ident(&name)
                ),
            )
            .await?;
            if !fks.iter().any(|(n, o, _, _)| *n == name && *o == on) {
                fks.push((name, on, def, rel_name));
            }
        }
        // Checks that read the column.
        for chk in sqlx::query(
            "select c.conname::text from pg_catalog.pg_constraint c
              where c.contype = 'c' and c.conrelid = $1::int8::pg_catalog.oid and $2::int2 = any(c.conkey)",
        )
        .persistent(false)
        .bind(rel)
        .bind(attnum)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| internal("list the checks", e))?
        {
            let name: String = chk.get(0);
            run(
                conn,
                "drop a check",
                format!("alter table {table} drop constraint {}", ident(&name)),
            )
            .await?;
        }
        found.push(FoundColumn {
            column,
            how: *how,
            table,
            rel,
            attnum,
            own_type: row.get(2),
            textual: row.get(3),
        });
    }
    // No code of the tenant may run while values are still in clear (FU1-R10-1 of the Kimi
    // review of run 10): the statements below would run it on every table they change.
    refuse_code_in_the_masking(conn, &found).await?;
    drop_domain_defaults(conn, plan).await?;
    // Keys, `UNIQUE` and exclusion constraints and unique indexes that hold a masked column:
    // dropped now and built again after the masking, so a pseudonym collision (or a NULL in a
    // key on a secret column) leaves out the one key, not the whole copy. Only after the
    // refusal above: an index whose expression or predicate calls code of the tenant refuses
    // the copy first, so no index that is built again can call a function of the tenant while
    // the copy's owner may still call the `ruum_copy` pseudonym functions under the SOURCE key
    // (a dictionary of the source's pseudonyms; Kimi review of D-3b, finding 1).
    for f in &found {
        drop_keys(conn, &f.table, f.rel, f.attnum, &f.column.table, &mut keys).await?;
    }
    // Pass 2: mask.
    for f in &found {
        let (column, table, col) = (f.column, &f.table, ident(&f.column.column));
        let (rel, attnum, own_type) = (f.rel, f.attnum, &f.own_type);
        match f.how {
            MaskAs::Pseudonym => {
                // A personal column of a type that is not a built-in base type (decision 0005
                // B-2) holds no value in the copy: it becomes `text` and `NULL`, and no
                // conversion of the tenant's type runs inside a pseudonym function.
                let Some(base) = types.get(&(rel as u32, attnum)).copied() else {
                    run(
                        conn,
                        "mask a personal column of a tenant-defined type",
                        format!(
                            "alter table {table} alter column {col} drop default;\n\
                             alter table {table} alter column {col} drop not null;\n\
                             alter table {table} alter column {col} type text using null::text"
                        ),
                    )
                    .await?;
                    continue;
                };
                run(
                    conn,
                    "mask a personal column",
                    format!(
                        "alter table {table} alter column {col} drop default;\n\
                         alter table {table} alter column {col} type text using {}",
                        lens::pseudonym_call_in(COPY_SCHEMA, &col, base)
                    ),
                )
                .await?;
            }
            MaskAs::Null => {
                // An empty value is kept: `NULL`, or the empty string of a built-in string type.
                // Any other type is not cast to `text`: a cast of a type of the tenant can be a
                // function of the tenant (`CREATE CAST ... WITH FUNCTION`), which would run on the
                // rows in clear (FU1-R10-1 of the Kimi review of run 10). So every non-`NULL`
                // value of such a column becomes `NULL`.
                let filled = if f.textual {
                    format!("{col} is not null and {col}::text <> ''")
                } else {
                    format!("{col} is not null")
                };
                // The `ALTER COLUMN TYPE` to the column's own type (no rewrite) drops the column's
                // `pg_statistic` rows and builds each extended statistics object on it again
                // without data (review FU-1 second review, required change 1). `ANALYZE` alone
                // keeps the source's rows of a column or statistics object whose target is 0,
                // and of a table with no row; the copy is a `TEMPLATE` copy, so it has them.
                // The default goes too (Kimi review of D-3b on `main`, finding 1): a secret
                // default is a real value in the catalog, and new rows would get it.
                run(
                    conn,
                    "mask a secret column",
                    format!(
                        "alter table {table} alter column {col} drop default;\n\
                         alter table {table} alter column {col} drop not null;\n\
                         update {table} set {col} = null where {filled};\n\
                         alter table {table} alter column {col} type {own_type} using {col}"
                    ),
                )
                .await?;
                let left: bool = sqlx::query(sqlx::AssertSqlSafe(format!(
                    "select exists (select 1 from {table} where {filled})"
                )))
                .persistent(false)
                .fetch_one(&mut *conn)
                .await
                .map_err(|e| internal("check a secret column", e))?
                .get(0);
                if left {
                    return Err(EngineError::Internal(format!(
                        "the secret column {}.{} still holds values after the masking",
                        column.table, column.column
                    )));
                }
            }
        }
    }
    // The type of a secret column stays, so the catalog still has the default that it once had.
    let secret: Vec<(i64, i16)> = found
        .iter()
        .filter(|f| f.how == MaskAs::Null)
        .map(|f| (f.rel, f.attnum))
        .collect();
    clear_missing_values(conn, Some(&secret)).await?;
    let mut refresh = Vec::new();
    for v in &views {
        v.make_again(conn).await?;
        if v.materialized {
            refresh.push(v.name.clone());
        }
    }
    // The keys first: a foreign key needs the key it references.
    let mut left_out = Vec::new();
    for k in keys {
        if !build_again(conn, "build a key or a unique index again", k.sql).await? {
            left_out.push(k.label);
        }
    }
    for (name, on, def, rel_name) in fks {
        let sql = format!("alter table {on} add constraint {} {def}", ident(&name));
        if !build_again(conn, "build a foreign key again", sql).await? {
            left_out.push(format!("{rel_name}.{name}"));
        }
    }
    // The masked tables, analyzed in step 4 ([`finish_masking`]), not here: `ANALYZE`
    // evaluates the expressions of extended statistics (`pg_statistic_ext.stxexprs`) as the
    // owner, and here the owner may still call the `ruum_copy` pseudonym functions under the
    // SOURCE key (review-d3b required change 1).
    let tables: Vec<String> = plan
        .columns
        .iter()
        .filter(|(c, _)| c.schema == "public")
        .map(|(c, _)| format!("public.{}", ident(&c.table)))
        .collect();
    let list: Option<String> = sqlx::query_scalar(
        "select pg_catalog.string_agg(distinct r::pg_catalog.text, ', ')
           from pg_catalog.unnest($1::text[]) t, pg_catalog.to_regclass(t) r
          where r is not null",
    )
    .persistent(false)
    .bind(&tables)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| internal("list the masked tables", e))?;
    left_out.sort();
    left_out.dedup();
    Ok(MaskOutcome {
        left_out,
        refresh,
        analyze: list,
    })
}

/// A key, a `UNIQUE` or exclusion constraint or a unique index that [`mask_columns`] dropped
/// before the masking and builds again after it.
struct KeyToBuild {
    /// The index of the key (one entry per index).
    index: i64,
    /// `table.name`, for [`CreatedDatabase::left_out`].
    label: String,
    /// The statement that builds it again.
    sql: String,
}

/// Drops the keys, `UNIQUE` and exclusion constraints and unique indexes of the table `rel`
/// (`table`: `public.name`, quoted; `table_name`: its plain name) that hold the column `attnum`
/// (as a key column or in an expression or predicate), and records how to build each again in
/// `keys`. The foreign keys that reference such a key are already dropped (pass 1 drops the
/// foreign keys from and to the column first). An index that is a partition of an index of a
/// partitioned table goes with the parent's. The other indexes on the column stay: `ALTER
/// COLUMN TYPE` builds them again, and only a unique one can fail on a collision.
async fn drop_keys(
    conn: &mut PgConnection,
    table: &str,
    rel: i64,
    attnum: i16,
    table_name: &str,
    keys: &mut Vec<KeyToBuild>,
) -> Result<(), EngineError> {
    let rows = sqlx::query(
        "select i.indexrelid::int8, x.relname::text, c.conname::text,
                case when c.oid is not null then pg_catalog.pg_get_constraintdef(c.oid)
                     else pg_catalog.pg_get_indexdef(i.indexrelid) end
           from pg_catalog.pg_index i
           join pg_catalog.pg_class x on x.oid = i.indexrelid
           left join pg_catalog.pg_constraint c
             on c.conindid = i.indexrelid and c.conrelid = i.indrelid and c.contype in ('p', 'u', 'x')
          where i.indrelid = $1::int8::pg_catalog.oid
            and (i.indisunique or i.indisprimary or i.indisexclusion or c.oid is not null)
            and not x.relispartition
            and ($2::int2 = any(i.indkey::int2[])
              or exists (select 1 from pg_catalog.pg_depend d
                          where d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass
                            and d.objid = i.indexrelid
                            and d.refclassid = 'pg_catalog.pg_class'::pg_catalog.regclass
                            and d.refobjid = i.indrelid and d.refobjsubid = $2::int2))
          order by i.indexrelid",
    )
    .persistent(false)
    .bind(rel)
    .bind(attnum)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the keys and unique indexes", e))?;
    for row in rows {
        let index: i64 = row.get(0);
        if keys.iter().any(|k| k.index == index) {
            continue;
        }
        let index_name: String = row.get(1);
        let constraint: Option<String> = row.get(2);
        let def: String = row.get(3);
        let (drop, sql, name) = match constraint {
            Some(con) => (
                format!("alter table {table} drop constraint {}", ident(&con)),
                format!("alter table {table} add constraint {} {def}", ident(&con)),
                con,
            ),
            None => (
                format!("drop index public.{}", ident(&index_name)),
                def,
                index_name,
            ),
        };
        run(conn, "drop a key or a unique index", drop).await?;
        keys.push(KeyToBuild {
            index,
            label: format!("{table_name}.{name}"),
            sql,
        });
    }
    Ok(())
}

/// Runs `sql` under a savepoint; `false` (and the savepoint rolled back) when it fails.
async fn build_again(
    conn: &mut PgConnection,
    what: &'static str,
    sql: String,
) -> Result<bool, EngineError> {
    run(conn, "savepoint", "savepoint ruum_rebuild".to_string()).await?;
    let built = run(conn, what, sql).await.is_ok();
    let end = if built {
        "release savepoint ruum_rebuild"
    } else {
        "rollback to savepoint ruum_rebuild"
    };
    run(conn, "end the savepoint", end.to_string()).await?;
    Ok(built)
}

/// A masked column of the copy, found in pass 1 of [`mask_columns`].
struct FoundColumn<'p> {
    column: &'p ColumnRef,
    how: MaskAs,
    /// `public.name`, quoted.
    table: String,
    rel: i64,
    attnum: i16,
    /// The column's own type and collation, for the `ALTER COLUMN TYPE` of a secret column.
    own_type: String,
    /// Whether the column is of a built-in string type (also through domains), so an empty
    /// string can be told from other values without a cast of the tenant.
    textual: bool,
}

/// Refuses a masked copy when its statements would run code of the tenant while values are
/// still in clear (FU1-R10-1 of the Kimi review of run 10). Step 2 masks one column after the
/// other, as the copy's owner. Triggers and rules are parked, but each `UPDATE` and each
/// `ALTER COLUMN TYPE` of a table also evaluates, on the rows in clear:
///
/// - every `CHECK` constraint of the table (also `NOT VALID` ones, also those that read no
///   masked column; the checks that read a masked column are dropped in pass 1, before this);
/// - every index expression and index predicate of the table;
/// - every generated column of the table;
/// - the checks of the domains that a secret column's type reaches (the `SET ... = NULL`
///   coerces to the domain);
/// - the canonical and subtype-difference functions of a range type that a key of an index of
///   the table holds (also through domains, arrays, multiranges and composite types): each
///   insert into a GiST index on a range calls the subtype difference to rank the pages, and
///   the range union calls the canonical function (second review of the run 10 fixes, R2-1). An
///   exclusion constraint is an index too;
///
/// and the same for each inheritance child or partition of the table (an `UPDATE` without
/// `ONLY` reaches them). Code there that calls a function of the tenant can read a table that
/// is not masked yet and write its values into one that is (`a_leak` masked first, then a check
/// on `people` copies `z_secrets` into it), so the copy would hold secrets in clear.
///
/// "Code of the tenant" is any function outside the allow-list ([`allow::allowed_cte`]: the
/// built-in functions of [`allow::ROW_FUNCTIONS`] that are not `VOLATILE`, and the functions of
/// built-in operators and casts) that is not a function of an extension (a member of an
/// extension, not owned by the copy's owner, in a schema that the owner cannot create in). A
/// built-in function outside the list is code of the tenant here too: `query_to_xml` reads any
/// table, and `lo_from_bytea` or `setval` write a value where the copy keeps it. An extension's
/// function sees only the values of its own row, and a check that reads a masked column of the
/// row is already dropped. The operator classes of indexes are not checked: a tenant needs a
/// superuser to make one.
///
/// The refusal is `Unsupported` and names each object; the transaction of step 2 rolls back
/// and the caller discards the copy.
async fn refuse_code_in_the_masking(
    conn: &mut PgConnection,
    found: &[FoundColumn<'_>],
) -> Result<(), EngineError> {
    if found.is_empty() {
        return Ok(());
    }
    let tables: Vec<String> = found.iter().map(|f| f.table.clone()).collect();
    let (secret_tables, secret_columns): (Vec<String>, Vec<String>) = found
        .iter()
        .filter(|f| f.how == MaskAs::Null)
        .map(|f| (f.table.clone(), f.column.column.clone()))
        .unzip();
    let sql = format!(
        "with recursive {listed},
allowed(oid) as (
  select l.oid from listed l
  union
  select p.oid from pg_catalog.pg_proc p
   where p.proowner operator(pg_catalog.<>)
           (select r.oid from pg_catalog.pg_roles r where r.rolname operator(pg_catalog.=) current_user)
     and not pg_catalog.has_schema_privilege(current_user, p.pronamespace, 'CREATE')
     and exists (select 1 from pg_catalog.pg_depend d
                  where d.classid operator(pg_catalog.=) 'pg_catalog.pg_proc'::pg_catalog.regclass
                    and d.objid operator(pg_catalog.=) p.oid
                    and d.deptype operator(pg_catalog.=) 'e'::pg_catalog.\"char\")
),
{edges},
code_types(oid) as (
  select k.contypid from pg_catalog.pg_constraint k
   where k.contypid operator(pg_catalog.<>) 0::pg_catalog.oid
     and k.contype operator(pg_catalog.=) 'c'::pg_catalog.\"char\"
     and {domain_check}
  union
  select e.src from type_edges e join code_types c on c.oid operator(pg_catalog.=) e.dst
),
code_ranges(oid) as (
  select r.rngtypid from pg_catalog.pg_range r
   where (r.rngsubdiff::pg_catalog.oid operator(pg_catalog.>=) 16384::pg_catalog.oid
          and not exists (select 1 from allowed a
                           where a.oid operator(pg_catalog.=) r.rngsubdiff::pg_catalog.oid))
      or (r.rngcanonical::pg_catalog.oid operator(pg_catalog.>=) 16384::pg_catalog.oid
          and not exists (select 1 from allowed a
                           where a.oid operator(pg_catalog.=) r.rngcanonical::pg_catalog.oid))
  union
  select e.src from type_edges e join code_ranges c on c.oid operator(pg_catalog.=) e.dst
),
planned(oid) as (
  select r::pg_catalog.oid from pg_catalog.unnest($1::pg_catalog.text[]) t, pg_catalog.to_regclass(t) r
   where r is not null
),
touched(oid) as (
  select p.oid from planned p
  union
  select i.inhrelid from pg_catalog.pg_inherits i
    join touched t on t.oid operator(pg_catalog.=) i.inhparent
),
found(what) as (
  select pg_catalog.format('check %I of %s', k.conname, k.conrelid::pg_catalog.regclass)
    from pg_catalog.pg_constraint k
   where k.conrelid operator(pg_catalog.=) any (array(select t.oid from touched t))
     and k.contype operator(pg_catalog.=) 'c'::pg_catalog.\"char\"
     and ({check_calls} or {check_types})
  union all
  select pg_catalog.format('index %s', i.indexrelid::pg_catalog.regclass)
    from pg_catalog.pg_index i
   where i.indrelid operator(pg_catalog.=) any (array(select t.oid from touched t))
     and ({index_calls} or {index_types} or {index_ranges})
  union all
  select pg_catalog.format('generated column %I of %s', a.attname, ad.adrelid::pg_catalog.regclass)
    from pg_catalog.pg_attrdef ad
    join pg_catalog.pg_attribute a
      on a.attrelid operator(pg_catalog.=) ad.adrelid and a.attnum operator(pg_catalog.=) ad.adnum
   where ad.adrelid operator(pg_catalog.=) any (array(select t.oid from touched t))
     and a.attgenerated operator(pg_catalog.<>) ''::pg_catalog.\"char\"
     and ({generated_calls} or {generated_types})
  union all
  select pg_catalog.format('the type of column %I of %s', a.attname, a.attrelid::pg_catalog.regclass)
    from rows from (pg_catalog.unnest($3::pg_catalog.text[]),
                   pg_catalog.unnest($4::pg_catalog.text[])) as sc(rel, col)
    join pg_catalog.pg_attribute a
      on a.attrelid operator(pg_catalog.=) pg_catalog.to_regclass(sc.rel)
     and a.attname operator(pg_catalog.=) sc.col::pg_catalog.name
     and a.attnum operator(pg_catalog.>) 0::pg_catalog.int2 and not a.attisdropped
   where a.atttypid operator(pg_catalog.=) any (array(select c.oid from code_types c))
)
select coalesce(pg_catalog.string_agg(what, ', ' order by what), '') from found",
        listed = allow::allowed_cte_as("listed", 2),
        edges = allow::type_edges_cte(),
        domain_check = allow::unlisted_calls("k.conbin::pg_catalog.text"),
        check_calls = allow::unlisted_calls("k.conbin::pg_catalog.text"),
        check_types = allow::coerces_to("k.conbin::pg_catalog.text", "code_types"),
        index_calls = allow::unlisted_calls(INDEX_TREE),
        index_types = allow::coerces_to(INDEX_TREE, "code_types"),
        index_ranges = INDEX_RANGES,
        generated_calls = allow::unlisted_calls("ad.adbin::pg_catalog.text"),
        generated_types = allow::coerces_to("ad.adbin::pg_catalog.text", "code_types"),
    );
    let names: String = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .persistent(false)
        .bind(&tables)
        .bind(allow::row_functions())
        .bind(&secret_tables)
        .bind(&secret_columns)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| internal("list the code that the masking would run", e))?;
    if names.is_empty() {
        return Ok(());
    }
    Err(EngineError::Unsupported(format!(
        "a masked copy would run code of the tenant on values that are not masked yet: {names}; \
         drop it or make it call only built-in functions, then copy again"
    )))
}

/// The stored trees of an index (`pg_index i`): its expressions and its predicate.
const INDEX_TREE: &str =
    "pg_catalog.concat_ws(' ', i.indexprs::pg_catalog.text, i.indpred::pg_catalog.text)";

/// A SQL condition on an index (`pg_index i`, with the CTE `code_ranges` in scope): a column of
/// the index (a key or an `INCLUDE` column) or one of its expressions has a type in
/// `code_ranges`, a range type with a canonical or subtype-difference function of the tenant
/// (second review of the run 10 fixes, R2-1).
const INDEX_RANGES: &str = "(exists (select 1 from pg_catalog.unnest(i.indkey::pg_catalog.int2[]) as k(n)
                 join pg_catalog.pg_attribute a
                   on a.attrelid operator(pg_catalog.=) i.indrelid
                  and a.attnum operator(pg_catalog.=) k.n
                where a.atttypid operator(pg_catalog.=) any (array(select c.oid from code_ranges c)))
        or exists (select 1 from pg_catalog.regexp_matches(
                            pg_catalog.concat_ws(' ', i.indexprs::pg_catalog.text, i.indpred::pg_catalog.text),
                            ':(?:vartype|resulttype|funcresulttype|opresulttype|consttype) ([1-9][0-9]*)', 'g') as m(g)
                    where m.g[1]::pg_catalog.oid operator(pg_catalog.=) any (array(select c.oid from code_ranges c))))";

/// Refuses a masked copy whose tables of the own schema do not have exactly the columns of the
/// catalog of the plan, with the same identity (review FU-1-3 of Kimi, FU1-R10-2 of its run 10
/// review). The platform reads the catalog and the classes before the engine drains the
/// source, so a migration can change the tables in between, and the classes go by name. A new
/// column is not in the plan, so it would be copied in clear. A rename or a swap gives a known
/// name to other data (`DROP COLUMN harmless; RENAME token TO harmless`): every name is still
/// known, but the secret values now sit under the name of a `normal` column. So each column of
/// the copy must be in the plan's catalog with the same `rel_oid`, `attnum` and `type_oid` (a
/// `TEMPLATE` copy keeps them), and each column of the plan's catalog must still be there. The
/// copy fails with `NotReady` (try again), and the caller discards it.
async fn check_planned_from(conn: &mut PgConnection, plan: &MaskPlan) -> Result<(), EngineError> {
    let Some(planned) = &plan.planned_from else {
        return Ok(());
    };
    type Pinned = Option<(u32, i16, u32)>;
    let pin =
        |id: &Option<ColumnIdentity>| -> Pinned { id.map(|i| (i.rel_oid, i.attnum, i.type_oid)) };
    let known: std::collections::HashMap<(&str, &str), Pinned> = planned
        .iter()
        .filter(|p| p.column.schema == "public")
        .map(|p| {
            (
                (p.column.table.as_str(), p.column.column.as_str()),
                pin(&p.identity),
            )
        })
        .collect();
    let catalog = super::catalog::read(conn).await?;
    let mut seen = std::collections::HashSet::new();
    let mut changed: Vec<String> = Vec::new();
    for t in catalog
        .tables
        .iter()
        .filter(|t| t.schema == "public" && t.kind == RelationKind::Table)
    {
        for c in &t.columns {
            let name = (t.name.as_str(), c.name.as_str());
            match known.get(&name) {
                None => changed.push(format!("{}.{} (new)", t.name, c.name)),
                Some(was) => {
                    seen.insert(name);
                    let now = pin(&c.identity);
                    if was.is_some() && now != *was {
                        changed.push(format!("{}.{} (changed)", t.name, c.name));
                    }
                }
            }
        }
    }
    for name in known.keys() {
        if !seen.contains(name) {
            changed.push(format!("{}.{} (gone)", name.0, name.1));
        }
    }
    if changed.is_empty() {
        return Ok(());
    }
    changed.sort();
    tracing::info!(
        columns = %changed.join(", "),
        "a masked copy is refused: the columns of the source are not those of its plan"
    );
    Err(EngineError::NotReady)
}

/// A view or materialized view of the tenant that a masked copy drops and makes again
/// ([`dependent_views`]).
struct DependentView {
    /// `public.name`, quoted.
    name: String,
    materialized: bool,
    /// The definition as `pg_get_viewdef` prints it in the owner's session.
    definition: String,
    /// `WITH (...)` options (`security_barrier`, `security_invoker`, `check_option`).
    options: Vec<String>,
    comment: Option<String>,
    /// The indexes of a materialized view (`pg_get_indexdef`).
    indexes: Vec<String>,
}

impl DependentView {
    fn kind_word(&self) -> &'static str {
        if self.materialized {
            "materialized view"
        } else {
            "view"
        }
    }

    fn refusal(&self, e: EngineError) -> EngineError {
        EngineError::Unsupported(format!(
            "a masked copy changes the columns that the {} {} reads, and cannot drop it and make it \
             again: {e}",
            self.kind_word(),
            self.name
        ))
    }

    /// Makes the view again over the masked tables. A view whose definition does not fit the
    /// masked columns (for example arithmetic on a personal number, which is now a pseudonym)
    /// refuses the copy. A materialized view is made again unpopulated: step 4 of the hand-over
    /// fills it from the masked tables after the `ruum_copy` functions are gone
    /// ([`finish_masking`]), or leaves it unpopulated when its query fails on them. It never
    /// keeps a value of the source.
    async fn make_again(&self, conn: &mut PgConnection) -> Result<(), EngineError> {
        let with = if self.options.is_empty() {
            String::new()
        } else {
            format!(" with ({})", self.options.join(", "))
        };
        let definition = self.definition.trim().trim_end_matches(';');
        if self.materialized {
            run(
                conn,
                "make a materialized view again, unpopulated",
                format!(
                    "create materialized view {}{with} as {definition} with no data",
                    self.name
                ),
            )
            .await
            .map_err(|e| self.refusal(e))?;
            for index in &self.indexes {
                run(
                    conn,
                    "make an index of a materialized view again",
                    index.clone(),
                )
                .await
                .map_err(|e| self.refusal(e))?;
            }
        } else {
            run(
                conn,
                "make a view again",
                format!("create view {}{with} as {definition}", self.name),
            )
            .await
            .map_err(|e| self.refusal(e))?;
        }
        if let Some(comment) = &self.comment {
            run(
                conn,
                "comment on a view again",
                format!(
                    "comment on {} {} is {}",
                    self.kind_word(),
                    self.name,
                    lens::literal(comment)
                ),
            )
            .await?;
        }
        Ok(())
    }
}

/// The views and materialized views of the database's own schema that read a column of `plan`,
/// directly or through other views, in the order in which they can be made (every view after
/// the views it reads). A view with a trigger or a rule of its own (other than `_RETURN`) would
/// lose it, so it refuses the copy (backlog 2026-11-09 S-8).
///
/// Every materialized view of the own schema is in the list too, with the views that read it
/// (review FU-1 required change 1). `pg_depend` names a column only for a direct read: a
/// whole-row reference (`SELECT p::text FROM people p`) depends on the table, and a read inside
/// a function depends on nothing. Such a materialized view would keep the source's rows.
/// Made again, it is filled from the masked tables, or left unpopulated when its query fails
/// (for example a function that reads a materialized view that is not made yet).
async fn dependent_views(
    conn: &mut PgConnection,
    plan: &MaskPlan,
) -> Result<Vec<DependentView>, EngineError> {
    let (tables, columns): (Vec<String>, Vec<String>) = plan
        .columns
        .iter()
        .filter(|(c, _)| c.schema == "public")
        .map(|(c, _)| (format!("public.{}", ident(&c.table)), c.column.clone()))
        .unzip();
    // No early return without columns: every materialized view of the own schema is in the
    // list (Kimi review of D-3b on `main`, finding 5).
    let rows = sqlx::query(
        "with recursive start as (
           select a.attrelid as rel, a.attnum as att
             from rows from (pg_catalog.unnest($1::text[]), pg_catalog.unnest($2::text[])) as m(t, c)
             join pg_catalog.pg_attribute a
               on a.attrelid = pg_catalog.to_regclass(m.t) and a.attname = m.c
              and a.attnum > 0 and not a.attisdropped),
         seed(oid) as (
           select r.ev_class
             from pg_catalog.pg_depend d
             join pg_catalog.pg_rewrite r on r.oid = d.objid
             join start s on d.refobjid = s.rel and d.refobjsubid = s.att
            where d.classid = 'pg_catalog.pg_rewrite'::pg_catalog.regclass
              and d.refclassid = 'pg_catalog.pg_class'::pg_catalog.regclass
              and r.ev_class <> d.refobjid
           union
           select c.oid from pg_catalog.pg_class c
            where c.relnamespace = 'public'::pg_catalog.regnamespace and c.relkind = 'm'),
         deps(oid, depth) as (
           select seed.oid, 1 from seed
           union
           select r.ev_class, deps.depth + 1
             from pg_catalog.pg_depend d
             join pg_catalog.pg_rewrite r on r.oid = d.objid
             join deps on d.refobjid = deps.oid
            where d.classid = 'pg_catalog.pg_rewrite'::pg_catalog.regclass
              and d.refclassid = 'pg_catalog.pg_class'::pg_catalog.regclass
              and r.ev_class <> deps.oid
              and deps.depth < 100)
         select pg_catalog.format('%I.%I', n.nspname, c.relname) as name,
                c.relkind = 'm' as materialized,
                pg_catalog.pg_get_viewdef(c.oid) as definition,
                coalesce(c.reloptions, '{}'::text[]) as options,
                pg_catalog.obj_description(c.oid, 'pg_class') as comment,
                coalesce((select pg_catalog.array_agg(pg_catalog.pg_get_indexdef(i.indexrelid) order by i.indexrelid)
                            from pg_catalog.pg_index i where i.indrelid = c.oid), '{}'::text[]) as indexes,
                (n.nspname <> 'public'
                 or exists (select 1 from pg_catalog.pg_trigger t where t.tgrelid = c.oid)
                 or exists (select 1 from pg_catalog.pg_rewrite w
                             where w.ev_class = c.oid and w.rulename <> '_RETURN')) as refused
           from deps
           join pg_catalog.pg_class c on c.oid = deps.oid
           join pg_catalog.pg_namespace n on n.oid = c.relnamespace
          where c.relkind in ('v', 'm')
          group by c.oid, n.nspname, c.relname, c.relkind, c.reloptions
          order by max(deps.depth), c.oid",
    )
    .persistent(false)
    .bind(&tables)
    .bind(&columns)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the views that read a masked column", e))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let name: String = row.get("name");
        if row.get::<bool, _>("refused") {
            return Err(EngineError::Unsupported(format!(
                "a masked copy changes the columns that the view {name} reads, and that view has \
                 a trigger or a rule of its own (or is outside the database's schema)"
            )));
        }
        out.push(DependentView {
            name,
            materialized: row.get("materialized"),
            definition: row.get("definition"),
            options: row.get("options"),
            comment: row.get("comment"),
            indexes: row.get("indexes"),
        });
    }
    Ok(out)
}

/// `copy_database`: a `TEMPLATE` copy of `source` after its drain.
pub(crate) async fn copy_database(
    engine: &PostgresEngine,
    source: &DatabaseRef,
    source_key: &PseudonymKey,
    new: &NewDatabase,
    data: &CopyData,
    key: &PseudonymKey,
) -> Result<CreatedDatabase, EngineError> {
    let state = engine.resolve(source).await?;
    let name = super::name_for(new);
    let new_roles = setup::new_roles();
    {
        // The lifecycle lock too (review D-4): the restore point sweep opens a database that
        // it finds closed under this lock, so it must never see this drain half way.
        let lifecycle = app_roles::lifecycle_lock(engine, &state.name).await?;
        let drained = async {
            let _ops = state.ops.lock().await;
            // Registered in the source until the copy is handed out, as in `restore_into_new`: the
            // copy holds the rows of its source, so one that cannot be dropped must not be lost.
            register_staging(engine, &state.name, &name).await?;
            let made = async {
                let guard = drain(engine, &state).await?;
                let copied =
                    setup::create_closed_database(engine, &name, Some(&state.name), true).await;
                let resumed = resume(engine, &state.name).await;
                drop(guard);
                copied?;
                resumed
            }
            .await;
            if made.is_err() {
                forget_copy(engine, &state.name, &name).await;
            }
            made
        }
        .await;
        app_roles::unlock(lifecycle).await;
        drained?;
    }
    let how = match data {
        CopyData::Full => Data::Keep,
        CopyData::SchemaOnly(plan) => Data::SchemaOnly(plan),
        CopyData::Masked(plan) => Data::Masked(plan, source_key),
    };
    let left_out =
        match hand_over(engine, &name, &state.meta.roles, new, &new_roles, how, key).await {
            Ok(left_out) => left_out,
            Err(e) => {
                setup::discard(engine, &name, &new_roles).await;
                forget_copy(engine, &state.name, &name).await;
                return Err(e);
            }
        };
    // Under the lock again: a restore of the source moves its registry to another database.
    let lifecycle = match app_roles::lifecycle_lock(engine, &state.name).await {
        Ok(lock) => lock,
        Err(e) => {
            setup::discard(engine, &name, &new_roles).await;
            forget_copy(engine, &state.name, &name).await;
            return Err(e);
        }
    };
    let out = hand_out(engine, &state.name, &name, &new_roles).await;
    app_roles::unlock(lifecycle).await;
    out?;
    finish(engine, name, new, new_roles, left_out)
}

fn finish(
    engine: &PostgresEngine,
    name: String,
    new: &NewDatabase,
    roles: Vec<EngineRole>,
    left_out: Vec<String>,
) -> Result<CreatedDatabase, EngineError> {
    let meta = Meta {
        tenant_id: new.tenant_id,
        node_id: new.node_id,
        roles: roles.clone(),
    };
    engine.remember(Arc::new(DbState::new(name.clone(), meta)));
    Ok(CreatedDatabase {
        database: DatabaseRef {
            tenant_id: new.tenant_id,
            node_id: new.node_id,
            cluster: engine.config.cluster.clone(),
            engine_name: name,
        },
        roles,
        left_out,
    })
}

/// The restore points of a database: (at, lsn, snapshot).
pub(crate) async fn restore_points(
    engine: &PostgresEngine,
    name: &str,
) -> Result<Vec<(OffsetDateTime, Option<String>, String)>, EngineError> {
    let mut conn = engine.dbhost(name).await?;
    let rows = sqlx::query("select at, lsn, snapshot from ruum_meta.restore_points order by at")
        .persistent(false)
        .fetch_all(&mut conn)
        .await;
    let _ = conn.close().await;
    Ok(rows
        .map_err(|e| internal("read the restore points", e))?
        .into_iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect())
}

fn find_point(
    points: &[(OffsetDateTime, Option<String>, String)],
    at: &RestorePointMark,
) -> Result<String, EngineError> {
    points
        .iter()
        .find(|(t, lsn, _)| *t == at.at && (at.wal_lsn.is_none() || at.wal_lsn == *lsn))
        .map(|(_, _, s)| s.clone())
        .ok_or(EngineError::RestorePointNotFound)
}

/// Registers `name` (a copy about to be made) in the restore point registry of the database
/// `live` before its `CREATE DATABASE`, with a time later than every row and no WAL position.
/// A process that stops before the copy is recorded or dropped leaves a registered name, so the
/// cap counts it and the sweep drops it under the retention rule (review D-4, Kimi finding 5).
async fn register_staging(
    engine: &PostgresEngine,
    live: &str,
    name: &str,
) -> Result<OffsetDateTime, EngineError> {
    let mut conn = engine.dbhost(live).await?;
    let at = staging_row(&mut conn, name).await;
    let _ = conn.close().await;
    at
}

/// The row of [`register_staging`], on a connection to the database that keeps it.
async fn staging_row(conn: &mut PgConnection, name: &str) -> Result<OffsetDateTime, EngineError> {
    Ok(sqlx::query(
        "insert into ruum_meta.restore_points (at, lsn, snapshot) \
         select greatest(pg_catalog.clock_timestamp(), \
                         coalesce(max(at) + interval '1 microsecond', '-infinity')), null, $1 \
         from ruum_meta.restore_points returning at",
    )
    .persistent(false)
    .bind(name)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| internal("register a staging copy", e))?
    .get(0))
}

/// Takes the row of [`register_staging`] out again (best effort: a row left behind only costs a
/// sweep that finds nothing to drop).
async fn unregister_staging(engine: &PostgresEngine, live: &str, name: &str) {
    if let Ok(mut conn) = engine.dbhost(live).await {
        let _ = sqlx::query("delete from ruum_meta.restore_points where snapshot = $1")
            .persistent(false)
            .bind(name)
            .execute(&mut conn)
            .await;
        let _ = conn.close().await;
    }
}

/// `create_restore_point`: the WAL position (`pg_create_restore_point` when `ruum_dbhost` may
/// call it, else `pg_current_wal_lsn`) and a snapshot database. The snapshot's name is
/// registered before it is made ([`register_staging`]); its row gets the real time and WAL
/// position at the end.
pub(crate) async fn create_restore_point(
    engine: &PostgresEngine,
    db: &DatabaseRef,
) -> Result<RestorePointMark, EngineError> {
    let state = engine.resolve(db).await?;
    // Serialize snapshot and binding lifecycle operations across server replicas.
    let _lifecycle = app_roles::lifecycle_lock(engine, &state.name).await?;
    let _ops = state.ops.lock().await;
    let snapshot = neutral_name("d_");
    let points = restore_points(engine, &state.name).await?;
    crate::check_snapshot_capacity(points.len())?;
    let last = points.last().map(|p| p.0);
    register_staging(engine, &state.name, &snapshot).await?;
    let made = make_restore_point(engine, &state, &snapshot, last).await;
    if made.is_err() {
        forget_copy(engine, &state.name, &snapshot).await;
    }
    made
}

/// The steps of [`create_restore_point`] after the registration of `snapshot`.
async fn make_restore_point(
    engine: &PostgresEngine,
    state: &DbState,
    snapshot: &str,
    last: Option<OffsetDateTime>,
) -> Result<RestorePointMark, EngineError> {
    let (mut at, lsn) = {
        let guard = drain(engine, state).await?;
        let marked = async {
            let mut admin = engine.admin().await?;
            let label = format!("ruum {snapshot}");
            let lsn = match sqlx::query("select pg_catalog.pg_create_restore_point($1)::text")
                .persistent(false)
                .bind(&label)
                .fetch_one(&mut *admin)
                .await
            {
                Ok(row) => row.get::<String, _>(0),
                Err(e) if sqlstate(&e).as_deref() == Some("42501") => {
                    sqlx::query("select pg_catalog.pg_current_wal_lsn()::text")
                        .persistent(false)
                        .fetch_one(&mut *admin)
                        .await
                        .map_err(|e| internal("read the WAL position", e))?
                        .get::<String, _>(0)
                }
                Err(e) => return Err(internal("create the restore point", e)),
            };
            let at: OffsetDateTime = sqlx::query("select pg_catalog.clock_timestamp()")
                .persistent(false)
                .fetch_one(&mut *admin)
                .await
                .map_err(|e| internal("read the time", e))?
                .get(0);
            drop(admin);
            setup::create_closed_database(engine, snapshot, Some(&state.name), false).await?;
            Ok::<_, EngineError>((at, lsn))
        }
        .await;
        let resumed = resume(engine, &state.name).await;
        drop(guard);
        let marked = marked?;
        resumed?;
        marked
    };
    if let Some(last) = last
        && at <= last
    {
        at = last + time::Duration::microseconds(1);
    }
    // Mark the snapshot, so no reference ever resolves to it, and close it.
    mark_snapshot(engine, snapshot).await?;
    let mut conn = engine.dbhost(&state.name).await?;
    let recorded =
        sqlx::query("update ruum_meta.restore_points set at = $1, lsn = $2 where snapshot = $3")
            .persistent(false)
            .bind(at)
            .bind(&lsn)
            .bind(snapshot)
            .execute(&mut conn)
            .await;
    let _ = conn.close().await;
    match recorded {
        Ok(done) if done.rows_affected() == 1 => Ok(RestorePointMark {
            at,
            wal_lsn: Some(lsn),
        }),
        Ok(_) => Err(EngineError::Internal(
            "the staging row of the restore point is gone".to_string(),
        )),
        Err(e) => Err(internal("record the restore point", e)),
    }
}

/// The comment on the database of a restore point (backlog D5-13). It is in the shared catalog, so
/// the engine knows a closed database as a restore point before it opens it. The cluster set-up
/// (`10-ruum-data.sh`) writes the same text on restore points made before the mark.
pub(crate) const RESTORE_POINT: &str = "ruum: restore point";

/// Marks the copy `name` as a snapshot (`ident.state`, an empty registry, the comment
/// [`RESTORE_POINT`]), so no reference ever resolves to it, and closes it to connections.
async fn mark_snapshot(engine: &PostgresEngine, name: &str) -> Result<(), EngineError> {
    set_allow_connections(engine, name, true).await?;
    let marked = async {
        let mut conn = engine.dbhost(name).await?;
        let r = run(
            &mut conn,
            "mark the snapshot",
            "update ruum_meta.ident set state = 'snapshot'; delete from ruum_meta.restore_points"
                .to_string(),
        )
        .await;
        let _ = conn.close().await;
        r?;
        let mut admin = engine.admin().await?;
        let mark = format!(
            "comment on database {} is {}",
            ident(name),
            lens::literal(RESTORE_POINT)
        );
        run(&mut admin, "mark the database of a restore point", mark).await
    }
    .await;
    let closed = set_allow_connections(engine, name, false).await;
    marked?;
    closed
}

/// `reopen_after_interrupted_restore`: a process that stopped between the drain and the
/// `resume` of [`restore_in_place`] (or of the drain of a restore point) leaves the database
/// closed to connections, so [`PostgresEngine::resolve`] cannot read it. Under the lifecycle
/// lock (no snapshot, restore or binding change of it runs on any replica), allow connections
/// again and check that the database is the one of `db`; when that check fails, close it again
/// (fail closed), still under the lock.
pub(crate) async fn reopen_after_interrupted_restore(
    engine: &PostgresEngine,
    db: &DatabaseRef,
) -> Result<(), EngineError> {
    if db.cluster != engine.config.cluster || !is_db_name(&db.engine_name) {
        return Err(EngineError::NotFound);
    }
    let lock = app_roles::lifecycle_lock(engine, &db.engine_name).await?;
    let result = async {
        let mut admin = engine.admin().await?;
        let closed: Option<bool> = sqlx::query_scalar(
            "select not datallowconn from pg_catalog.pg_database where datname = $1",
        )
        .persistent(false)
        .bind(&db.engine_name)
        .fetch_optional(&mut *admin)
        .await
        .map_err(|e| internal("read the connection flag", e))?;
        drop(admin);
        let opened = match closed {
            None => return Err(EngineError::NotFound),
            Some(true) => {
                if let Err(e) = resume(engine, &db.engine_name).await {
                    // The server may have applied it although the answer was lost: close
                    // again (best effort), so an error never leaves the database open.
                    let _ = set_allow_connections(engine, &db.engine_name, false).await;
                    return Err(e);
                }
                true
            }
            Some(false) => false,
        };
        let checked = engine.resolve(db).await.map(|_| ());
        if checked.is_err() && opened {
            set_allow_connections(engine, &db.engine_name, false).await?;
        }
        checked
    }
    .await;
    app_roles::unlock(lock).await;
    result
}

/// Keep the engine mapping until DROP succeeds so an interrupted sweep can retry.
pub(crate) async fn drop_restore_point(
    engine: &PostgresEngine,
    db: &DatabaseRef,
    mark: &RestorePointMark,
) -> Result<(), EngineError> {
    let state = engine.resolve(db).await?;
    let _lifecycle = app_roles::lifecycle_lock(engine, &state.name).await?;
    let _ops = state.ops.lock().await;
    let points = restore_points(engine, &state.name).await?;
    let Ok(name) = find_point(&points, mark) else {
        return Ok(());
    };
    let mut admin = engine.admin().await?;
    run(
        &mut admin,
        "drop the restore point",
        format!("drop database if exists {}", ident(&name)),
    )
    .await?;
    drop(admin);
    let mut conn = engine.dbhost(&state.name).await?;
    sqlx::query("delete from ruum_meta.restore_points where at = $1 and snapshot = $2")
        .persistent(false)
        .bind(mark.at)
        .bind(name)
        .execute(&mut conn)
        .await
        .map_err(|e| internal("forget the restore point", e))?;
    Ok(())
}

/// Drops the copy `name` if it exists; true when it is gone.
async fn drop_snapshot(engine: &PostgresEngine, name: &str) -> bool {
    #[cfg(test)]
    if engine.fail_discard.load(Ordering::SeqCst) {
        return false;
    }
    match engine.admin().await {
        Ok(mut admin) => run(
            &mut admin,
            "drop a snapshot",
            format!("drop database if exists {}", ident(name)),
        )
        .await
        .is_ok(),
        Err(_) => false,
    }
}

/// Drops the copy `name`, and only when it is gone takes its row out of the registry of `live`:
/// a copy that could not be dropped stays registered, so the cap counts it and the sweep drops
/// it later (review D-4 re-check, Kimi finding 5).
async fn forget_copy(engine: &PostgresEngine, live: &str, name: &str) {
    if drop_snapshot(engine, name).await {
        unregister_staging(engine, live, name).await;
    }
}

/// The last step of a copy: takes `name` out of the registry of `live`. The caller holds the
/// lifecycle lock of `live`.
async fn hand_out(
    engine: &PostgresEngine,
    live: &str,
    name: &str,
    new_roles: &[EngineRole],
) -> Result<(), EngineError> {
    // The registration must go before the copy is handed to the caller: a name left in the
    // registry is dropped by the sweep. So a failure here discards the copy.
    let unregistered = async {
        let mut conn = engine.dbhost(live).await?;
        let r = sqlx::query("delete from ruum_meta.restore_points where snapshot = $1")
            .persistent(false)
            .bind(name)
            .execute(&mut conn)
            .await
            .map_err(|e| internal("take the staging copy out of the registry", e));
        let _ = conn.close().await;
        r.map(|_| ())
    }
    .await;
    if let Err(e) = unregistered {
        // The delete may have committed although its answer was lost: register the copy again
        // before the discard, so a copy that cannot be dropped stays registered (review D-4
        // re-check 2, Kimi finding 5).
        let registered = async {
            let mut conn = engine.dbhost(live).await?;
            let present: bool = sqlx::query_scalar(
                "select exists(select 1 from ruum_meta.restore_points where snapshot = $1)",
            )
            .persistent(false)
            .bind(name)
            .fetch_one(&mut conn)
            .await
            .map_err(|e| internal("look for the staging copy", e))?;
            let r = if present {
                Ok(())
            } else {
                staging_row(&mut conn, name).await.map(|_| ())
            };
            let _ = conn.close().await;
            r
        }
        .await;
        setup::discard(engine, name, new_roles).await;
        if registered.is_ok() {
            forget_copy(engine, live, name).await;
        }
        return Err(e);
    }
    Ok(())
}

/// `restore_into_new`: a copy of the snapshot of the restore point, handed over to new roles.
pub(crate) async fn restore_into_new(
    engine: &PostgresEngine,
    source: &DatabaseRef,
    at: &RestorePointMark,
    new: &NewDatabase,
    key: &PseudonymKey,
) -> Result<CreatedDatabase, EngineError> {
    let state = engine.resolve(source).await?;
    // Serialize snapshot and binding lifecycle operations across server replicas.
    let _lifecycle = app_roles::lifecycle_lock(engine, &state.name).await?;
    let snapshot = {
        let _gate = engine.enter(&state).await?;
        let points = restore_points(engine, &state.name).await?;
        // Room for the copy until it is handed over (review D-4 re-check, new defect 1).
        crate::check_snapshot_capacity(points.len())?;
        find_point(&points, at)?
    };
    let name = super::name_for(new);
    let new_roles = setup::new_roles();
    // Registered in the source until the copy is handed over, so a process that stops half way
    // leaves no copy that the cap and the sweep cannot see (review D-4, Kimi finding 5).
    register_staging(engine, &state.name, &name).await?;
    if let Err(e) = setup::create_closed_database(engine, &name, Some(&snapshot), true).await {
        forget_copy(engine, &state.name, &name).await;
        return Err(e);
    }
    let made = async {
        // The snapshot is marked; make the copy live before the hand-over. Its registry is
        // emptied too: a snapshot that an interrupted restore left unmarked may still name the
        // snapshots of its source.
        let mut conn = engine.dbhost(&name).await?;
        let r = run(
            &mut conn,
            "make the copy live",
            "update ruum_meta.ident set state = 'live'; delete from ruum_meta.restore_points"
                .to_string(),
        )
        .await;
        let _ = conn.close().await;
        r?;
        hand_over(
            engine,
            &name,
            &state.meta.roles,
            new,
            &new_roles,
            Data::Keep,
            key,
        )
        .await
    }
    .await;
    if let Err(e) = made {
        setup::discard(engine, &name, &new_roles).await;
        forget_copy(engine, &state.name, &name).await;
        return Err(e);
    }
    hand_out(engine, &state.name, &name, &new_roles).await?;
    finish(engine, name, new, new_roles, Vec::new())
}

/// `restore_in_place`: the database becomes a copy of the snapshot of the restore point. The
/// new copy is made first; then the names are swapped and the old database dropped, so a failure
/// leaves the database as it was. The roles stay; the restore points stay; the objects of `mask`
/// are made again with `key`, and the lens is built again (`mask` holds no `CREATE` afterwards).
pub(crate) async fn restore_in_place(
    engine: &PostgresEngine,
    db: &DatabaseRef,
    at: &RestorePointMark,
    key: &PseudonymKey,
) -> Result<(), EngineError> {
    restore_in_place_keeping(engine, db, at, key, None)
        .await
        .map_err(|f| f.error)
}

/// [`restore_in_place`]; with `safety`, the old database is not dropped after the swap: it
/// becomes the snapshot of the restore point `safety`, and the earlier snapshot of that point
/// is dropped. So the safety point holds every write up to the swap (review D-4, Kimi finding
/// 1). The copies made here are registered before they exist ([`register_staging`]): the new
/// copy in the live database until the swap, the database that leaves (the old one, or the
/// earlier snapshot of `safety`) in the new one from the swap on.
pub(crate) async fn restore_in_place_keeping(
    engine: &PostgresEngine,
    db: &DatabaseRef,
    at: &RestorePointMark,
    key: &PseudonymKey,
    safety: Option<(&RestorePointMark, &dyn crate::Fence)>,
) -> Result<(), RestoreFailure> {
    let (safety, fence) = match safety {
        Some((mark, fence)) => (Some(mark), Some(fence)),
        None => (None, None),
    };
    let unchanged = |error| RestoreFailure {
        error,
        changed: false,
    };
    let state = engine.resolve(db).await.map_err(unchanged)?;
    // Serialize snapshot and binding lifecycle operations across server replicas.
    let _lifecycle = app_roles::lifecycle_lock(engine, &state.name)
        .await
        .map_err(unchanged)?;
    let _ops = state.ops.lock().await;
    let points = restore_points(engine, &state.name)
        .await
        .map_err(unchanged)?;
    let snapshot = find_point(&points, at).map_err(unchanged)?;
    let earlier = safety
        .map(|m| find_point(&points, m))
        .transpose()
        .map_err(unchanged)?;
    // Room for the staging copy (review D-4 re-check, new defect 1). The rollback to the safety
    // point is never refused: it may go one staging copy above the cap for its run.
    if safety.is_some_and(|s| s != at) {
        crate::check_snapshot_capacity(points.len()).map_err(unchanged)?;
    }
    // The app roles of now stay (card D-5), not those of the restore point, and so does the
    // flag of a database in the trash.
    let (apps, apps_suspended) = async {
        let mut conn = engine.dbhost(&state.name).await?;
        let rows = app_roles::read_rows(&mut conn).await;
        let suspended = app_roles::access_suspended(&mut conn).await;
        let _ = conn.close().await;
        Ok::<_, EngineError>((rows?, suspended?))
    }
    .await
    .map_err(unchanged)?;
    let fresh = neutral_name("d_");
    let old = neutral_name("d_");
    // The database that leaves at the swap: the old one, or the earlier safety snapshot.
    let leaving = earlier.clone().unwrap_or_else(|| old.clone());
    register_staging(engine, &state.name, &fresh)
        .await
        .map_err(unchanged)?;
    let prepared = async {
        setup::create_closed_database(engine, &fresh, Some(&snapshot), true).await?;
        let mut conn = engine.dbhost(&fresh).await?;
        let membership = engine.membership.lock().await;
        let r = async {
            run(&mut conn, "begin", "begin".to_string()).await?;
            run(
                &mut conn,
                "make the copy live",
                "update ruum_meta.ident set state = 'live'; delete from ruum_meta.restore_points"
                    .to_string(),
            )
            .await?;
            for (t, lsn, snap) in &points {
                // The safety point names the old database from the swap on.
                let snap = if earlier.as_ref() == Some(snap) {
                    &old
                } else {
                    snap
                };
                sqlx::query(
                    "insert into ruum_meta.restore_points (at, lsn, snapshot) values ($1, $2, $3)",
                )
                .persistent(false)
                .bind(t)
                .bind(lsn)
                .bind(snap)
                .execute(&mut conn)
                .await
                .map_err(|e| internal("keep the restore points", e))?;
            }
            staging_row(&mut conn, &leaving).await?;
            // The snapshot holds the objects of mask as they were then (also from before a
            // fix, review-masking-2 F-1): make them again, with the key, and build the lens.
            setup::rebuild_lens(&mut conn, &state.meta.roles, key).await?;
            // The restore point holds the grants of the app roles of its time. Those that are
            // gone since were taken out of it when they were dropped (`app_roles::drop_role`);
            // any other role leaves, and the app roles of now get their grants again after the
            // swap.
            let keep: Vec<String> = state
                .meta
                .roles
                .iter()
                .map(|r| r.role_name.clone())
                .chain(apps.iter().map(|r| r.role_name.clone()))
                .collect();
            let foreign = app_roles::foreign_roles(&mut conn, &keep).await?;
            app_roles::strip_in_tx(&mut conn, state.meta.role(RoleKind::Owner), false, &foreign)
                .await?;
            app_roles::write_rows(&mut conn, &apps).await?;
            if apps_suspended || app_roles::access_suspended(&mut conn).await? {
                app_roles::write_access(&mut conn, apps_suspended).await?;
            }
            run(&mut conn, "commit", "commit".to_string()).await
        }
        .await;
        drop(membership);
        let _ = conn.close().await;
        r?;
        set_allow_connections(engine, &fresh, false).await?;
        drain(engine, &state).await
    }
    .await;
    let guard = match prepared {
        Ok(guard) => guard,
        Err(e) => {
            forget_copy(engine, &state.name, &fresh).await;
            return Err(unchanged(e));
        }
    };
    // The caller's fence, under the lifecycle lock and right before the swap: a recovery of
    // this restore waits for this lock, so a worker that lost its platform lock stops here
    // (review D-4 re-check, Kimi finding 3).
    if let Some(fence) = fence
        && !fence.holds().await
    {
        let _ = resume(engine, &state.name).await;
        drop(guard);
        forget_copy(engine, &state.name, &fresh).await;
        return Err(unchanged(EngineError::NotReady));
    }
    let swapped = async {
        let mut admin = engine.admin().await?;
        run(
            &mut admin,
            "swap the databases",
            format!(
                "alter database {cur} rename to {old};\n\
                 alter database {fresh} rename to {cur};",
                cur = ident(&state.name),
                old = ident(&old),
                fresh = ident(&fresh),
            ),
        )
        .await
    }
    .await;
    if let Err(e) = swapped {
        // The answer may be lost after the swap: the caller must treat the database as changed.
        // Every name stays registered in the database that serves now, so nothing leaks.
        let _ = resume(engine, &state.name).await;
        drop(guard);
        forget_copy(engine, &state.name, &fresh).await;
        return Err(RestoreFailure {
            error: e,
            changed: true,
        });
    }
    let opened = async {
        setup::grant_connect(engine, &state.name, &state.meta.roles).await?;
        app_roles::grant_connect(engine, &state.name, &apps).await?;
        resume(engine, &state.name).await
    }
    .await;
    drop(guard);
    if earlier.is_some() {
        let logins: Vec<String> = state
            .meta
            .roles
            .iter()
            .filter(|r| r.kind != RoleKind::Mask)
            .map(|r| r.role_name.clone())
            .chain(apps.iter().map(|r| r.role_name.clone()))
            .collect();
        keep_old_as_safety(engine, &state.name, &old, &leaving, &logins).await;
    } else {
        forget_copy(engine, &state.name, &old).await;
    }
    opened.map_err(|error| RestoreFailure {
        error,
        changed: true,
    })?;
    // Best effort, as before D-4 (review D-4, 1): the data is restored already, and the catalog
    // sync of the caller (`sync_lens`) grants the app roles again.
    if let Err(e) = app_roles::regrant_all_held(engine, &state).await {
        tracing::warn!(database = %state.name, error = %e, "app role grants not renewed after a restore");
    }
    Ok(())
}

/// Takes CONNECT and TEMPORARY on the database `name` from PUBLIC and from `logins`.
async fn revoke_connect(
    engine: &PostgresEngine,
    name: &str,
    logins: &[String],
) -> Result<(), EngineError> {
    let from: Vec<String> = std::iter::once("public".to_string())
        .chain(logins.iter().map(|l| ident(l)))
        .collect();
    let mut admin = engine.admin().await?;
    run(
        &mut admin,
        "take the connect grants of a safety copy",
        format!(
            "revoke connect, temporary on database {} from {}",
            ident(name),
            from.join(", ")
        ),
    )
    .await
}

/// After the swap of [`restore_in_place_keeping`]: `old` (the database as it was right before
/// the swap) is the snapshot of the safety point already (the registry of `live` names it); mark
/// it, then drop `earlier` (its snapshot before). When `old` cannot be marked, nothing is dropped
/// (review D-4 re-check, Kimi finding 1): `old` holds the only copy of the writes since the
/// safety point. It stays registered unmarked, which is safe: no reference names it, and every
/// copy made from a snapshot is made live and gets an empty registry. `earlier` stays registered
/// as a staging copy until the sweep drops it.
async fn keep_old_as_safety(
    engine: &PostgresEngine,
    live: &str,
    old: &str,
    earlier: &str,
    logins: &[String],
) {
    // `old` still carries the CONNECT grants of the live database (its roles and app roles):
    // take them away before it is opened for the mark, so no app can connect to the safety
    // copy, not even while it is open (review D-4 re-check 2). When that fails it stays closed
    // and unmarked.
    if let Err(e) = revoke_connect(engine, old, logins).await {
        tracing::warn!(database = %live, error = %e, "the database before the restore is kept unmarked");
        return;
    }
    match mark_snapshot(engine, old).await {
        Ok(()) => forget_copy(engine, live, earlier).await,
        Err(e) => {
            tracing::warn!(database = %live, error = %e, "the database before the restore is kept unmarked");
        }
    }
}

/// `drop_database`: the drain, the snapshots, the database, its roles.
pub(crate) async fn drop_database(
    engine: &PostgresEngine,
    db: &DatabaseRef,
) -> Result<(), EngineError> {
    let state = match engine.resolve(db).await {
        Ok(state) => state,
        Err(EngineError::NotFound) => return drop_gone(engine, db).await,
        Err(e) => return Err(e),
    };
    let lock = app_roles::lifecycle_lock(engine, &state.name).await?;
    let r = drop_resolved(engine, db, &state).await;
    app_roles::unlock(lock).await;
    r
}

/// [`drop_database`] for a caller that holds the lifecycle lock of `db`.
pub(super) async fn drop_database_locked(
    engine: &PostgresEngine,
    db: &DatabaseRef,
) -> Result<(), EngineError> {
    match engine.resolve(db).await {
        Ok(state) => drop_resolved(engine, db, &state).await,
        Err(EngineError::NotFound) => drop_gone(engine, db).await,
        Err(e) => Err(e),
    }
}

async fn drop_resolved(
    engine: &PostgresEngine,
    db: &DatabaseRef,
    state: &DbState,
) -> Result<(), EngineError> {
    match drop_live(engine, state).await {
        // Gone under a cached state (another process dropped it): finish its app roles.
        Err(EngineError::NotFound) => drop_gone(engine, db).await,
        other => other,
    }
}

/// The steps of `drop_database` on a database that the engine resolved.
async fn drop_live(engine: &PostgresEngine, state: &DbState) -> Result<(), EngineError> {
    let _ops = state.ops.lock().await;
    if state.dropped.load(Ordering::SeqCst) {
        return Err(EngineError::NotFound);
    }
    let points = restore_points(engine, &state.name).await?;
    // Its app roles go with it (card D-5): no login from now on, their sessions end, and after
    // the database they leave every other database that names them. The mark on each role
    // outlives the database, so a retry finishes what this call leaves (`drop_gone`). A failed
    // read of the roles stops the drop (a role left out would have no mark).
    let apps = app_roles::names(engine, &state.name).await?;
    app_roles::refuse_logins(engine, &apps).await?;
    // The step 2 roles too (backlog D5-13): another database's owner can name them in a grant.
    let tenant = state.meta.tenant_id;
    app_roles::mark_for_drop(engine, &state.name, tenant, &apps, &state.meta.roles).await?;
    let guard = drain(engine, state).await?;
    state.dropped.store(true, Ordering::SeqCst);
    engine.forget(&state.name);
    let dropped = async {
        let mut admin = engine.admin().await?;
        run(
            &mut admin,
            "drop the database",
            format!("drop database {}", ident(&state.name)),
        )
        .await
    }
    .await;
    if let Err(e) = dropped {
        state.dropped.store(false, Ordering::SeqCst);
        let _ = resume(engine, &state.name).await;
        drop(guard);
        return Err(e);
    }
    drop(guard);
    for (_, _, snapshot) in points {
        drop_snapshot(engine, &snapshot).await;
    }
    // Every marked role of the database (of the apps and of step 2), also one that another
    // process's try marked: out of the app budget first (a role that another database holds back
    // counts for nothing until a retry drops it), out of every other database that names it,
    // then dropped.
    app_roles::drop_marked(engine, &state.name).await
}

/// `drop_database` of a database that is gone: the roles that an earlier try marked and
/// could not drop are dropped now ([`app_roles::drop_marked`]), and only then `NotFound`. So a
/// retried purge never takes the missing database for a finished drop (Kimi run 15 on D-5).
async fn drop_gone(engine: &PostgresEngine, db: &DatabaseRef) -> Result<(), EngineError> {
    if db.cluster == engine.config.cluster && super::is_db_name(&db.engine_name) {
        app_roles::drop_marked(engine, &db.engine_name).await?;
    }
    Err(EngineError::NotFound)
}

/// A test-only probe: one statement that step 2 runs as the copy's owner, in its own
/// transaction, after the data change and before the commit (so before step 3 drops the
/// `ruum_copy` entry points). Keyed by the copy's node ID, so parallel tests do not share one
/// (backlog 2026-11-26 T-90).
#[cfg(test)]
pub(crate) mod step_2_probe {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    use uuid::Uuid;

    static PROBES: LazyLock<Mutex<HashMap<Uuid, String>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    /// Step 2 of the copy with node ID `node` runs `sql`.
    pub(crate) fn set(node: Uuid, sql: &str) {
        PROBES.lock().unwrap().insert(node, sql.to_string());
    }

    pub(super) fn take(node: Uuid) -> Option<String> {
        PROBES.lock().unwrap().remove(&node)
    }
}
