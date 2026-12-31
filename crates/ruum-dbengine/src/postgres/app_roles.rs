//! The roles of app bindings on the data cluster (card D-5; decisions 0004-14, 0004-32 and
//! 0006-3; `docs/STEP3.md` "How an app runs" rule 2, the role half).
//!
//! **The role.** One LOGIN role per (database, kind, binding), `r_` + 16 random hex like every
//! role, made by `ruum_dbhost`: `NOINHERIT NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION
//! NOBYPASSRLS CONNECTION LIMIT <n>`, member of no role, no role granted to it. It has `CONNECT`
//! on its own database only (`create_closed_database` revokes `CONNECT` and `TEMPORARY` from
//! `PUBLIC` on every database, the cluster set-up closes `postgres` and `template1`). In its
//! database it has `USAGE` on `public` and `extensions` and nothing in the Ruum schemas
//! (`ruum_meta`, `ruum_mask`, `ruum_masked`, `ruum_nosecret`: no pseudonym oracle, no key). Lens
//! `base`: `search_path = public, extensions`, a role setting.
//!
//! **Its grants.** `app_read`: `SELECT` on every table, view and materialized view of `public`,
//! `USAGE, SELECT` on its sequences. `app_write`: also `INSERT, UPDATE, DELETE`, and `UPDATE` on
//! sequences. Never `TRUNCATE`, `REFERENCES`, `TRIGGER`, ownership or DDL. This is the minimum
//! the engine grants: the tenant's own `owner` may give its app roles more in its own database
//! (backlog D5-11). Large objects: plain Postgres lets any role make them, but the cluster
//! set-up revokes the volatile `lo_*` functions from `PUBLIC` (backlog D5-12); should an app
//! role own one anyway, it goes to the owner when the role leaves a database. Tables of a later
//! migration get the same rights through `ALTER DEFAULT PRIVILEGES` of the `owner` kind, and the
//! engine grants again after every `apply_migration` and `sync_lens` ([`regrant_all`]). The
//! grants on tables run in an `owner` session (the owner owns the tables); the schema grants run
//! as `ruum_dbhost` (it owns the schemas and the database). A routine of `public` that runs with
//! the rights of its owner: a migration takes the right of `PUBLIC` to call it away at its end and
//! gives it to every app role by name, now and later (`session::close_to_public`).
//!
//! **Limits.** Role settings `statement_timeout` and `idle_in_transaction_session_timeout` (the
//! app may lower or raise them in its own session; they are defaults), `temp_file_limit` (a
//! superuser setting: the app cannot raise it; set when `ruum_dbhost` holds `SET` on it, else a
//! warning, backlog D5-3, and [`credentials`] refuses unless
//! [`super::PostgresConfig::app_require_temp_file_limit`] is off), and a connection limit per
//! role. The sum of the connection limits
//! of every app role of the cluster stays under a budget (half of `max_connections` by default,
//! [`super::PostgresConfig::app_connection_budget`]), checked under an advisory lock when a role
//! is made: app roles are refused first, the platform's roles keep the rest.
//!
//! **Passwords.** [`credentials`] sets a new random password (32 bytes of the OS RNG, as hex)
//! with `VALID UNTIL`. The engine sends a SCRAM-SHA-256 verifier, never the password, so the
//! server's statement log cannot hold it either. The password lives only in the returned
//! [`AppCredentials`] (whose `Debug` and `Display` hide it).
//!
//! **Two roles of one binding (card DB-RENEW).** Postgres keeps one password per role, so a new
//! password for the version of an app that starts would take the database away from the version
//! that still ends. So [`credentials`] knows the *holder* of a password (the deployment): the
//! same holder gets a new password on its own role; another holder gets the role whose password
//! is not in use, or a second role of the same binding, made when it is first needed. With both
//! in use the one issued longer ago is taken, so the version before the newest one keeps its
//! own. A role that goes to another holder is emptied first ([`empty_role`]): no login, no
//! password, no session, since any role may change its own password. It also gets a new name, so a
//! login of the holder before that is still in progress names no role any more, however long it
//! takes; nothing waits for it (backlog T508-1). The caller's fence is asked under the lifecycle lock before anything changes, so a
//! late start of a version that is not the live one any more takes no role. The second role is a row of the engine's list like the first, with the same kind,
//! binding, grants, settings and end, and it inherits the rights of the first one, so a right or a
//! row policy that the owner gave to that one holds for it too; its first name comes from the one of the first
//! role ([`second_name`]), its row says that it is the second ([`SECOND_SQL`]), and [`list`] shows one role per binding. The holder and the time of issue
//! are in the role's comment, which only `ruum_dbhost` can write ([`role_comment`]). The time only
//! orders the passwords of a binding, so it always grows, also when the clock goes back.
//! [`end_older`] shortens the life of the other password once the new version is the live one,
//! and each repair ends the sessions that outlive a password, whichever role has it
//! ([`end_outlived`], backlog T-621). The second role is not counted in the
//! budget (it is there for the short time of a release): for that time a binding can hold twice
//! its connection limit. In the worst case (a release of every app at the same moment, with a full
//! budget) app roles may ask for twice the budget (provisional).
//!
//! **The engine's list.** The app roles are rows of `ruum_meta.roles` with a binding. The meta
//! data of a database ([`super::Meta`]) holds the seven roles of step 2 only; the app roles are
//! read fresh for each use. A role is recorded before it is made, so a crash leaves a row
//! without a role (made on the next `create_app_role`) and never a role that no list names.
//!
//! **Ending a role.** Suspend: `NOLOGIN` and its sessions end, also one that is still logging in;
//! the call fails while one still runs ([`end_sessions`]). A database in the trash suspends all its app roles and keeps a flag
//! (`ruum_meta.app_access`, [`set_access`]): a role made while it is set is made `NOLOGIN`, and
//! no password is issued. Drop: `NOLOGIN`, sessions end, what it owns goes to the owner and
//! every right and default privilege it holds or owns in the database goes ([`strip_in_tx`]),
//! then in the database's restore points, then in any other database of the engine whose owner
//! named it in a grant or a policy ([`strip_elsewhere`]), `DROP ROLE`, then the row. A grant
//! made again between the strip and `DROP ROLE` (2BP01) makes the step strip and try again, up
//! to [`DROP_ATTEMPTS`] times. `drop_database` first marks its app roles with a comment that
//! names the database ([`mark_for_drop`]) and, once the database is gone, sets their connection
//! limit to 0 (out of the budget); a retried `drop_database` of the gone database drops the
//! marked roles that the first try left ([`drop_marked`]) before it answers `NotFound`. The
//! engine's locks of a database are per process; `create_app_role`, `suspend_app_access` /
//! `resume_app_access` and `drop_database` also take a lock of the whole cluster for the
//! database ([`lifecycle_lock`]), so a role made or resumed by another server replica never
//! escapes a purge.
//! `ruum_dbhost` may only signal or revoke with the privileges of the role or the owner, so it
//! takes membership in them inside the one transaction of the step and gives it back before
//! the commit (a failure rolls the grant back too).
//!
//! **Copies never carry app grants.** A `TEMPLATE` copy holds the source's ACLs. The hand-over
//! of a copy (a branch, `copyNode`, a template) and of a restore into a new node strips every
//! role that the copy depends on and that is not one of its own roles ([`foreign_roles`]),
//! before the copy is handed out (`copy.rs`). A restore point keeps the grants and policies of
//! the app roles of its time, so a restore in place gives them back exactly; when an app role
//! is dropped, it leaves the restore points of its database too ([`drop_role`]), so it never
//! blocks `DROP ROLE` and never comes back.

use super::copy::{
    leftover_dependencies, restore_points, revoke_old_rights, set_allow_connections,
};
use super::errors::{internal, sqlstate};
use super::lens::{ident, literal};
use super::setup::{self, run};
use super::{DbState, PostgresEngine, neutral_name};
use crate::error::EngineError;
use crate::model::*;
use crate::role::{RoleKind, RoleRef};
use rand::TryRng;
use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection, Row};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

/// The `search_path` of an app role: lens `base` (decision 0004-34 g).
pub(crate) const APP_SEARCH_PATH: &str = "public, extensions";

/// The key of the advisory lock that serializes the budget check and `CREATE ROLE`.
const BUDGET_LOCK: i64 = 0x5275_756d_4435; // "RuumD5"

/// How often the end of an app role strips and tries `DROP ROLE` again when a dependency came
/// back after the strip (2BP01: another database's owner granted the role a right again).
pub(crate) const DROP_ATTEMPTS: usize = 5;

/// The comment on a role whose database `drop_database` drops: this text and the name of the
/// database. It is in the shared catalog, so it outlives the database and its meta data. On an app
/// role the [`tenant_tag`] stays in front ([`APP_DROPPED_WITH`]).
const DROPPED_WITH: &str = "ruum: dropped with ";

/// At the end of the comment on an app role that a `drop_database` marked, before the name of the
/// database ([`marked`]). What the comment said before stays in front (the [`tenant_tag`], the
/// holder of the password), because the database can live on (a drop that failed, then
/// a restore from the trash): the pooler's login and the tenant's share both go by the tag.
const APP_DROPPED_WITH: &str = ", dropped with ";

/// After the name of the database in the comment on one of its step 2 roles (backlog D5-13), so
/// the app roles go first.
const PLATFORM_ROLE: &str = " (platform)";

/// The text before the database name in the key of [`lifecycle_lock`].
const LIFECYCLE_KEY: &str = "ruum lifecycle ";

/// A warning once per process when `ruum_dbhost` may not set `temp_file_limit`.
static TEMP_FILE_WARNED: AtomicBool = AtomicBool::new(false);

/// The kind and binding of an app role reference, or `InvalidRole`.
fn require_app(role: &RoleRef) -> Result<(RoleKind, Uuid), EngineError> {
    match role.binding() {
        Some(b) if role.kind().is_app() => Ok((role.kind(), b)),
        _ => Err(EngineError::InvalidRole(format!(
            "{} is not an app role",
            role.kind().as_str()
        ))),
    }
}

/// One row of `ruum_meta.roles` with a binding.
#[derive(Debug, Clone)]
pub(crate) struct AppRow {
    pub kind: RoleKind,
    pub binding: Uuid,
    pub role_name: String,
    /// The second role of its binding.
    pub second: bool,
}

/// The column of `ruum_meta.roles` that says which role of a binding is the second one. Made when it
/// is first needed: without it (a database or a restore point of an earlier release) the name says
/// it ([`second_name`]).
const SECOND_SQL: &str =
    "alter table ruum_meta.roles add column if not exists second boolean not null default false";

/// The app rows of the database of `conn` (a `ruum_dbhost` connection).
pub(crate) async fn read_rows(conn: &mut PgConnection) -> Result<Vec<AppRow>, EngineError> {
    let seconds: Vec<String> = sqlx::query_scalar(
        "select role_name from ruum_meta.roles r
          where pg_catalog.to_jsonb(r) ->> 'second' = 'true'",
    )
    .persistent(false)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("read the second app roles", e))?;
    let mut rows: Vec<AppRow> = setup::read_roles(conn)
        .await?
        .into_iter()
        .filter_map(|r| match (r.kind.is_app(), r.binding) {
            (true, Some(binding)) => Some(AppRow {
                kind: r.kind,
                binding,
                second: seconds.contains(&r.role_name),
                role_name: r.role_name,
            }),
            _ => None,
        })
        .collect();
    let named: Vec<String> = rows.iter().map(|r| second_name(&r.role_name)).collect();
    for row in &mut rows {
        row.second |= named.contains(&row.role_name);
    }
    Ok(rows)
}

/// Records `row` in the database of `conn` (a `ruum_dbhost` connection).
async fn insert_row(conn: &mut PgConnection, row: &AppRow) -> Result<(), EngineError> {
    run(
        conn,
        "make room for the second app role",
        SECOND_SQL.to_string(),
    )
    .await?;
    sqlx::query(
        "insert into ruum_meta.roles (kind, binding, role_name, second) values ($1, $2, $3, $4)",
    )
    .persistent(false)
    .bind(row.kind.as_str())
    .bind(row.binding)
    .bind(&row.role_name)
    .bind(row.second)
    .execute(&mut *conn)
    .await
    .map_err(|e| internal("record the app role", e))?;
    Ok(())
}

/// The names of the app roles of the database `name`. A read that fails is an error, never an
/// empty list: `drop_database` and the drain act on every app role of the list, and a role
/// left out would outlive its database with no mark (Kimi run 15 on D-5).
pub(crate) async fn names(engine: &PostgresEngine, name: &str) -> Result<Vec<String>, EngineError> {
    #[cfg(test)]
    if engine.fail_app_names.load(Ordering::SeqCst) {
        return Err(EngineError::Internal(
            "read the app roles: failed by the test".to_string(),
        ));
    }
    let mut conn = engine.dbhost(name).await?;
    let rows = read_rows(&mut conn).await;
    let _ = conn.close().await;
    Ok(rows?.into_iter().map(|r| r.role_name).collect())
}

/// `rolcanlogin` of a role, `None` when it does not exist.
async fn can_login(engine: &PostgresEngine, name: &str) -> Result<Option<bool>, EngineError> {
    let mut admin = engine.admin().await?;
    let row = sqlx::query("select rolcanlogin from pg_catalog.pg_roles where rolname = $1")
        .persistent(false)
        .bind(name)
        .fetch_optional(&mut *admin)
        .await
        .map_err(|e| internal("read an app role", e))?;
    Ok(row.map(|r| r.get(0)))
}

/// The role settings of an app role (after `RESET ALL`), with `temp_file_limit` when
/// `ruum_dbhost` may set it; and whether it may.
async fn settings_sql(
    engine: &PostgresEngine,
    conn: &mut PgConnection,
    name: &str,
) -> Result<(String, bool), EngineError> {
    let c = &engine.config;
    let role = ident(name);
    let mut sql = format!(
        "alter role {role} set search_path = {APP_SEARCH_PATH};\n\
         alter role {role} set statement_timeout = {};\n\
         alter role {role} set idle_in_transaction_session_timeout = {};\n",
        c.app_statement_timeout
            .as_millis()
            .clamp(1, i32::MAX as u128),
        c.app_idle_in_transaction_timeout
            .as_millis()
            .clamp(1, i32::MAX as u128),
    );
    let may: bool =
        sqlx::query("select pg_catalog.has_parameter_privilege('temp_file_limit', 'SET')")
            .persistent(false)
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| internal("check the right on temp_file_limit", e))?
            .get(0);
    if may {
        sql.push_str(&format!(
            "alter role {role} set temp_file_limit = {};\n",
            c.app_temp_file_limit_kb
        ));
    } else if !TEMP_FILE_WARNED.swap(true, Ordering::SeqCst) {
        tracing::warn!(
            "ruum_dbhost may not set temp_file_limit: app roles get no temp file limit until the \
             data cluster set-up grants SET on it (backlog D5-3)"
        );
    }
    Ok((sql, may))
}

/// The comment on an app role that names its tenant, for the tenant's share of the app budget
/// (backlog D5-10, card B-1d): this text and [`tenant_tag`]. A comment is readable by every role
/// of the cluster, so it holds a hash of the tenant ID, never the ID.
const TENANT_TAG: &str = "ruum: app of ";

/// The neutral tag of a tenant in [`TENANT_TAG`] comments: 16 hex characters of a SHA-256 of
/// the tenant ID. It links the app roles of one tenant to each other (so the engine can sum
/// them) and to nothing else.
pub(crate) fn tenant_tag(tenant: Uuid) -> String {
    let digest = Sha256::digest(format!("ruum tenant {tenant}").as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("{TENANT_TAG}{}", &hex[..16])
}

/// The part of a role's comment that says it is the second role of its binding.
const SECOND: &str = " second";

/// The text before the holder in a role's comment.
const HOLDER: &str = " for ";

/// The holder in the comment of a role between two holders ([`empty_role`]).
const NOBODY: &str = "-";

/// The comment of an app role: the tag of its tenant, whether it is the second role of its
/// binding, and who holds its password since when ([`holder_tag`], microseconds of the
/// cluster's clock). Every role of the cluster can read it, so it holds no ID.
fn role_comment(tag: &str, second: bool, hold: Option<(&str, i64)>) -> String {
    let second = if second { SECOND } else { "" };
    match hold {
        Some((holder, issued)) => format!("{tag}{second}{HOLDER}{holder} {issued}"),
        None => format!("{tag}{second}"),
    }
}

/// What a role's comment says without the mark of a dropped database, and the database that the mark
/// names. An engine of before card DATA-STG wrote the mark ([`DROPPED_WITH`]) in the place of all else.
fn mark_of(comment: &str) -> (&str, Option<&str>) {
    if let Some(database) = comment.strip_prefix(DROPPED_WITH) {
        return ("", Some(database));
    }
    match comment.split_once(APP_DROPPED_WITH) {
        Some((rest, database)) => (rest, Some(database)),
        None => (comment, None),
    }
}

/// The comment `rest` with the mark of `database` behind it ([`mark_of`]). Both stay: after a drop
/// that failed the database lives on, and its roles still need their tenant, holder and order.
/// `ruum_pooler.login()` (deploy/dev/postgres-data/initdb/10-ruum-data.sh) reads every form that this
/// engine writes. It refuses the mark of an engine of before card DATA-STG, which no cluster with a
/// pooler ever had; the next password of such a role (each start of its app) writes this form.
fn marked(rest: &str, database: Option<&str>) -> String {
    match database {
        None => rest.to_string(),
        Some(database) => format!("{rest}{APP_DROPPED_WITH}{database}"),
    }
}

/// The neutral tag of the holder of a password (a hash, as [`tenant_tag`]).
fn holder_tag(holder: Uuid) -> String {
    let digest = Sha256::digest(format!("ruum holder {holder}").as_bytes());
    hex::encode(&digest[..8])
}

/// The holder and the time of issue in a role's comment.
fn hold_of(comment: &str) -> Option<(String, i64)> {
    let (_, hold) = mark_of(comment).0.split_once(HOLDER)?;
    let (holder, issued) = hold.split_once(' ')?;
    Some((holder.to_string(), issued.parse().ok()?))
}

/// The first name of the second role of the binding whose first role is `first`.
pub(crate) fn second_name(first: &str) -> String {
    let digest = Sha256::digest(format!("ruum second role of {first}").as_bytes());
    format!("r_{}", hex::encode(&digest[..8]))
}

/// The sum of the connection limits of the app roles of one tenant (by its [`tenant_tag`], also
/// with the mark of a drop behind it), without the second roles.
async fn tenant_used(conn: &mut PgConnection, tag: &str) -> Result<i64, EngineError> {
    let row = sqlx::query(
        "select coalesce(sum(rolconnlimit), 0)::int8 from pg_catalog.pg_roles
          where rolname ~ '^r_[0-9a-f]{16}$' and rolconnlimit > 0
            and pg_catalog.split_part(pg_catalog.split_part(
                  pg_catalog.shobj_description(oid, 'pg_authid'), ',', 1), $2, 1) = $1",
    )
    .persistent(false)
    .bind(tag)
    .bind(HOLDER)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| internal("read the tenant's share of the app budget", e))?;
    Ok(row.get(0))
}

/// The share of the app budget that one tenant's app roles may hold: the setting, or a tenth of
/// the budget.
fn tenant_share(engine: &PostgresEngine, budget: i64) -> i64 {
    engine
        .config
        .app_tenant_share
        .map(i64::from)
        .unwrap_or(budget / 10)
}

/// The sum of the connection limits of every app role of the cluster (without the second
/// roles), and the budget.
async fn budget(
    engine: &PostgresEngine,
    conn: &mut PgConnection,
) -> Result<(i64, i64), EngineError> {
    let row = sqlx::query(
        "select coalesce((select sum(rolconnlimit) from pg_catalog.pg_roles
                           where rolname ~ '^r_[0-9a-f]{16}$' and rolconnlimit > 0
                             and coalesce(pg_catalog.shobj_description(oid, 'pg_authid'), '')
                                 !~ '^ruum: app of [0-9a-f]{16} second'), 0)::int8,
                (select setting::int8 from pg_catalog.pg_settings where name = 'max_connections')",
    )
    .persistent(false)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| internal("read the app connection budget", e))?;
    let used: i64 = row.get(0);
    let max: i64 = row.get(1);
    let budget = engine
        .config
        .app_connection_budget
        .map(i64::from)
        .unwrap_or(max / 2);
    Ok((used, budget))
}

/// Makes the cluster role of an app (or nothing when it exists), with its settings and
/// `CONNECT` on its own database, in one transaction under the budget lock. While the apps of
/// its database are suspended (`login` false: the database is in the trash), the role is made,
/// or made again, `NOLOGIN`. A new role must fit the cluster's app budget and the share of
/// `tenant` (the tenant of the database's `ruum_meta.ident`; backlog D5-10); its comment names
/// the tenant by [`tenant_tag`]. The second role of a binding (`second`) takes no part of either.
async fn make_cluster_role(
    engine: &PostgresEngine,
    database: &str,
    name: &str,
    login: bool,
    tenant: Uuid,
    second: bool,
) -> Result<(), EngineError> {
    let mut admin = engine.admin().await?;
    let result = async {
        run(&mut admin, "begin", "begin".to_string()).await?;
        sqlx::query("select pg_catalog.pg_advisory_xact_lock($1)")
            .persistent(false)
            .bind(BUDGET_LOCK)
            .execute(&mut *admin)
            .await
            .map_err(|e| internal("lock the app connection budget", e))?;
        let exists: bool =
            sqlx::query("select exists (select 1 from pg_catalog.pg_roles where rolname = $1)")
                .persistent(false)
                .bind(name)
                .fetch_one(&mut *admin)
                .await
                .map_err(|e| internal("look for the app role", e))?
                .get(0);
        if !exists {
            let limit = i64::from(engine.config.app_connection_limit);
            let (used, budget) = budget(engine, &mut admin).await?;
            // The tenant's share of the budget (backlog D5-10): one tenant never takes the
            // room of all the others. Checked under the same lock as the budget.
            let tag = tenant_tag(tenant);
            if !second {
                if used + limit > budget {
                    return Err(EngineError::PermissionDenied(
                        "app_connection_budget".to_string(),
                    ));
                }
                if tenant_used(&mut admin, &tag).await? + limit > tenant_share(engine, budget) {
                    return Err(EngineError::PermissionDenied(
                        "app_connection_budget".to_string(),
                    ));
                }
            }
            let role = ident(name);
            let mut sql = format!(
                "create role {role} login noinherit nosuperuser nocreatedb nocreaterole \
                   noreplication nobypassrls connection limit {limit} password null;\n\
                 comment on role {role} is {};\n",
                literal(&role_comment(&tag, second, None))
            );
            if !login {
                sql.push_str(&format!("alter role {role} nologin;\n"));
            }
            sql.push_str(&settings_sql(engine, &mut admin, name).await?.0);
            run(&mut admin, "create the app role", sql).await?;
        } else if !login {
            run(
                &mut admin,
                "suspend the app role",
                format!("alter role {} nologin", ident(name)),
            )
            .await?;
        }
        run(
            &mut admin,
            "grant connect to the app role",
            format!(
                "grant connect on database {} to {}",
                ident(database),
                ident(name)
            ),
        )
        .await?;
        run(&mut admin, "commit", "commit".to_string()).await
    }
    .await;
    if result.is_err() {
        let _ = run(&mut admin, "rollback", "rollback".to_string()).await;
    }
    result
}

/// The table grants of an app role (in an `owner` session: the owner owns the tables).
fn table_grants_sql(kind: RoleKind, name: &str) -> String {
    let role = ident(name);
    let mut sql = format!(
        "grant select on all tables in schema public to {role};\n\
         grant usage, select on all sequences in schema public to {role};\n\
         alter default privileges in schema public grant select on tables to {role};\n\
         alter default privileges in schema public grant usage, select on sequences to {role};\n"
    );
    if kind == RoleKind::AppWrite {
        sql.push_str(&format!(
            "grant insert, update, delete on all tables in schema public to {role};\n\
             grant update on all sequences in schema public to {role};\n\
             alter default privileges in schema public grant insert, update, delete on tables to {role};\n\
             alter default privileges in schema public grant update on sequences to {role};\n"
        ));
    }
    sql
}

/// The kinds of the platform that keep the right to call a routine that a migration closed to
/// `PUBLIC`: `secret_read` reads the tenant's own views, and a write runs the checks, the
/// generated columns and the index expressions of its table with the rights of the writer.
pub(super) const ROUTINE_KINDS: [RoleKind; 3] =
    [RoleKind::SecretRead, RoleKind::Write, RoleKind::MaskedWrite];

/// Gives the roles `names` `EXECUTE` on the routines that a migration closed to `PUBLIC`:
/// `ruum_dbhost` holds the right by name there as the mark (`session::close_to_public`, backlog
/// D2-7). A role that is gone by now (an app that was unbound) is left out. In an `owner` session,
/// or as `ruum_dbhost` while it inherits the owner.
pub(super) fn routine_grants_sql(names: &[String]) -> String {
    let names: Vec<String> = names.iter().map(|n| literal(n)).collect();
    format!(
        "do $routines$
         declare r record; who text;
         begin
           select pg_catalog.string_agg(pg_catalog.quote_ident(g.rolname), ', ') into who
             from pg_catalog.pg_roles g
            where g.rolname operator(pg_catalog.=) any (array[{}]::pg_catalog.name[]);
           if who is null then return; end if;
           for r in select p.oid::pg_catalog.regprocedure as name from pg_catalog.pg_proc p
                     where p.pronamespace operator(pg_catalog.=) 'public'::pg_catalog.regnamespace
                       and p.prosecdef
                       and exists (select 1 from pg_catalog.aclexplode(p.proacl) a
                                    where a.grantee operator(pg_catalog.=) 'ruum_dbhost'::pg_catalog.regrole::pg_catalog.oid
                                      and a.grantor operator(pg_catalog.=) p.proowner)
           loop
             execute pg_catalog.format('grant execute on routine %s to %s', r.name, who);
           end loop;
         end $routines$;\n",
        names.join(", ")
    )
}

/// Grants the schemas (as `ruum_dbhost`, in `conn`) and the tables (in an `owner` session) to
/// the app roles `rows`.
async fn grant(
    engine: &PostgresEngine,
    state: &DbState,
    conn: &mut PgConnection,
    rows: &[AppRow],
) -> Result<(), EngineError> {
    if rows.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = rows.iter().map(|r| ident(&r.role_name)).collect();
    run(
        conn,
        "grant the schemas to the app roles",
        format!(
            "grant usage on schema public, extensions to {}",
            names.join(", ")
        ),
    )
    .await?;
    let mut sql: String = rows
        .iter()
        .map(|r| table_grants_sql(r.kind, &r.role_name))
        .collect();
    let raw: Vec<String> = rows.iter().map(|r| r.role_name.clone()).collect();
    sql.push_str(&routine_grants_sql(&raw));
    let owner = engine.pool(state, RoleKind::Owner);
    let mut lease = owner.acquire(engine).await?;
    match run(lease.conn(), "grant the tables to the app roles", sql).await {
        Ok(()) => {
            lease.release(engine).await;
            Ok(())
        }
        Err(e) => {
            lease.close().await;
            Err(e)
        }
    }
}

/// Grants again to every app role of the database (after a migration and a lens sync), so a
/// table that a migration made in another way, or revoked, follows the kinds table. Logs a
/// failure and goes on: the change it follows is committed. Takes `state.ops`, so a grant never
/// lands between the strip and the `DROP ROLE` of [`drop_role`].
pub(crate) async fn regrant_all(engine: &PostgresEngine, state: &DbState) {
    let _ops = state.ops.lock().await;
    if let Err(e) = regrant_all_held(engine, state).await {
        tracing::warn!(database = %state.name, error = %e, "app role grants not renewed");
    }
}

/// A restore can only complete once the bindings of the live database work again.
pub(crate) async fn regrant_all_held(
    engine: &PostgresEngine,
    state: &DbState,
) -> Result<(), EngineError> {
    let mut conn = engine.dbhost(&state.name).await?;
    let result = async {
        let rows = read_rows(&mut conn).await?;
        grant(engine, state, &mut conn, &rows).await
    }
    .await;
    let _ = conn.close().await;
    result
}

// ------------------------------------------------------------- the apps of a database in the trash

/// The table of the flag "the apps of this database are suspended" (its database is in the
/// trash). Made when it is first needed: a database made before it has none (not suspended).
const ACCESS_TABLE_SQL: &str = "create table if not exists ruum_meta.app_access \
     (id int primary key check (id = 1), suspended boolean not null)";

/// Whether the apps of the database of `conn` (a `ruum_dbhost` connection) are suspended.
pub(crate) async fn access_suspended(conn: &mut PgConnection) -> Result<bool, EngineError> {
    let exists: bool =
        sqlx::query("select pg_catalog.to_regclass('ruum_meta.app_access') is not null")
            .persistent(false)
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| internal("look for the app access flag", e))?
            .get(0);
    if !exists {
        return Ok(false);
    }
    let row = sqlx::query("select suspended from ruum_meta.app_access where id = 1")
        .persistent(false)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| internal("read the app access flag", e))?;
    Ok(row.map(|r| r.get::<bool, _>(0)).unwrap_or(false))
}

/// Sets the flag (in the caller's transaction, or as one statement each).
pub(crate) async fn write_access(
    conn: &mut PgConnection,
    suspended: bool,
) -> Result<(), EngineError> {
    run(
        conn,
        "make the app access flag",
        ACCESS_TABLE_SQL.to_string(),
    )
    .await?;
    sqlx::query(
        "insert into ruum_meta.app_access (id, suspended) values (1, $1)
         on conflict (id) do update set suspended = excluded.suspended",
    )
    .persistent(false)
    .bind(suspended)
    .execute(&mut *conn)
    .await
    .map_err(|e| internal("write the app access flag", e))?;
    Ok(())
}

/// A copy starts with its apps not suspended (it has no app role; its source may be in the
/// trash).
pub(crate) async fn forget_access(conn: &mut PgConnection) -> Result<(), EngineError> {
    if access_suspended(conn).await? {
        write_access(conn, false).await?;
    }
    Ok(())
}

/// A lock of the whole cluster on the life of the database `name` (an advisory lock of a
/// session of its own, keyed by the name): `create_app_role`, `drop_app_role`,
/// `app_credentials`, `suspend_app_access` / `resume_app_access`, `suspend_app_role` /
/// `resume_app_role` and `drop_database` hold it, so these steps of different server
/// replicas never interleave (Kimi run 15 on D-5, third round). Held until the returned
/// session closes ([`unlock`]); a session that breaks or is dropped ends and lets it go.
/// Take it before the per-process locks of the database (`ops`, the gate).
pub(crate) async fn lifecycle_lock(
    engine: &PostgresEngine,
    name: &str,
) -> Result<PgConnection, EngineError> {
    let mut conn = PgConnection::connect_with(&engine.config.dbhost_options())
        .await
        .map_err(|e| internal("connect for the lifecycle lock", e))?;
    let locked =
        sqlx::query("select pg_catalog.pg_advisory_lock(pg_catalog.hashtextextended($1, 0))")
            .persistent(false)
            .bind(format!("{LIFECYCLE_KEY}{name}"))
            .execute(&mut conn)
            .await;
    if let Err(e) = locked {
        let _ = conn.close().await;
        return Err(internal("take the lifecycle lock of a database", e));
    }
    Ok(conn)
}

/// Lets the lock of [`lifecycle_lock`] go (the session ends).
pub(crate) async fn unlock(conn: PgConnection) {
    let _ = conn.close().await;
}

/// `suspend_app_access` and `resume_app_access`: the flag first (so a role made later is made
/// `NOLOGIN`, and no password is issued), then every app role of the list; on suspend their
/// sessions end, and the call fails while one is still running.
pub(crate) async fn set_access(
    engine: &PostgresEngine,
    db: &DatabaseRef,
    login: bool,
) -> Result<(), EngineError> {
    let state = engine.resolve(db).await?;
    let lock = lifecycle_lock(engine, &state.name).await?;
    let r = set_access_locked(engine, &state, login).await;
    unlock(lock).await;
    r
}

async fn set_access_locked(
    engine: &PostgresEngine,
    state: &DbState,
    login: bool,
) -> Result<(), EngineError> {
    let _ops = state.ops.lock().await;
    let mut conn = engine.dbhost(&state.name).await?;
    let rows = async {
        write_access(&mut conn, !login).await?;
        read_rows(&mut conn).await
    }
    .await;
    let _ = conn.close().await;
    let mut names = Vec::new();
    for row in rows? {
        if can_login(engine, &row.role_name).await?.is_some() {
            names.push(row.role_name);
        }
    }
    if names.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = names.iter().map(|n| ident(n)).collect();
    let mut admin = engine.admin().await?;
    let sql: String = list
        .iter()
        .map(|r| {
            format!(
                "alter role {r} {};\n",
                if login { "login" } else { "nologin" }
            )
        })
        .collect();
    run(&mut admin, "suspend or resume the app roles", sql).await?;
    drop(admin);
    if !login {
        end_sessions(engine, &names, None).await?;
    }
    Ok(())
}

/// `create_app_role`.
pub(crate) async fn create(
    engine: &PostgresEngine,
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
    let state = engine.resolve(db).await?;
    let lock = lifecycle_lock(engine, &state.name).await?;
    let r = create_locked(engine, db, &state, kind, binding).await;
    unlock(lock).await;
    r
}

async fn create_locked(
    engine: &PostgresEngine,
    db: &DatabaseRef,
    state: &DbState,
    kind: RoleKind,
    binding: Uuid,
) -> Result<AppRole, EngineError> {
    let _gate = engine.enter(state).await?;
    let _ops = state.ops.lock().await;
    #[cfg(test)]
    {
        let pause = engine.create_pause.lock().take();
        if let Some((reached, go)) = pause {
            reached.notify_one();
            go.notified().await;
        }
    }
    // Under the lifecycle lock: a database that another replica dropped is gone here.
    let mut conn = engine.dbhost(&state.name).await?;
    // Sessions that did not end: the repair does the rest of its work first and then fails.
    let mut left: Option<EngineError> = None;
    let result = async {
        let rows = read_rows(&mut conn).await?;
        let first = first_of(&rows, kind, binding);
        let second = match &first {
            Some(first) => tidy_second(engine, &mut conn, &rows, first).await?,
            None => None,
        };
        let names: Vec<String> = [&first, &second]
            .into_iter()
            .flatten()
            .map(|r| r.role_name.clone())
            .collect();
        end_outlived(engine, &names, &mut left).await?;
        let row = match first {
            Some(row) => row,
            None => {
                // The row first: a crash leaves a row without a role, made on the next call.
                let row = AppRow {
                    kind,
                    binding,
                    role_name: neutral_name("r_"),
                    second: false,
                };
                insert_row(&mut conn, &row).await?;
                row
            }
        };
        let login = !access_suspended(&mut conn).await?;
        let tenant = ident_tenant(&mut conn, db).await?;
        if let Err(e) =
            make_cluster_role(engine, &state.name, &row.role_name, login, tenant, false).await
        {
            // Over the budget: no role and no row.
            if matches!(&e, EngineError::PermissionDenied(_)) {
                let _ = sqlx::query("delete from ruum_meta.roles where role_name = $1")
                    .persistent(false)
                    .bind(&row.role_name)
                    .execute(&mut conn)
                    .await;
            }
            return Err(e);
        }
        // A crash can leave the second role without its rights.
        let granted: Vec<AppRow> = [Some(row.clone()), second].into_iter().flatten().collect();
        grant(engine, state, &mut conn, &granted).await?;
        Ok(row)
    }
    .await;
    let _ = conn.close().await;
    let row = result?;
    if let Some(e) = left {
        return Err(e);
    }
    let suspended = !can_login(engine, &row.role_name).await?.unwrap_or(false);
    Ok(AppRole {
        database: db.clone(),
        kind,
        binding,
        role_name: row.role_name,
        suspended,
    })
}

/// The tenant of the database of `conn` (a `ruum_dbhost` connection), from its
/// `ruum_meta.ident`: the database itself says whose share a new role counts against, not the
/// caller. A database without the row (not a live database of this engine) is refused, and so
/// is one whose tenant is not the tenant of `db`.
async fn ident_tenant(conn: &mut PgConnection, db: &DatabaseRef) -> Result<Uuid, EngineError> {
    let tenant: Option<Uuid> =
        sqlx::query_scalar("select tenant_id from ruum_meta.ident where id = 1")
            .persistent(false)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| internal("read the tenant of the database", e))?;
    match tenant {
        Some(t) if t == db.tenant_id => Ok(t),
        _ => Err(EngineError::NotFound),
    }
}

/// `app_roles`.
pub(crate) async fn list(
    engine: &PostgresEngine,
    db: &DatabaseRef,
) -> Result<Vec<AppRole>, EngineError> {
    let state = engine.resolve(db).await?;
    let _gate = engine.enter(&state).await?;
    let mut conn = engine.dbhost(&state.name).await?;
    let rows = read_rows(&mut conn).await;
    let _ = conn.close().await;
    let rows = rows?;
    let mut out = Vec::new();
    for row in rows.iter().filter(|r| !r.second).cloned() {
        let suspended = !can_login(engine, &row.role_name).await?.unwrap_or(false);
        out.push(AppRole {
            database: db.clone(),
            kind: row.kind,
            binding: row.binding,
            role_name: row.role_name,
            suspended,
        });
    }
    Ok(out)
}

/// The first role of a binding in `rows`.
fn first_of(rows: &[AppRow], kind: RoleKind, binding: Uuid) -> Option<AppRow> {
    rows.iter()
        .find(|r| r.kind == kind && r.binding == binding && !r.second)
        .cloned()
}

/// The rows of an app role reference: the first role of the binding, then the second one.
async fn find_all(
    engine: &PostgresEngine,
    state: &DbState,
    role: &RoleRef,
) -> Result<Vec<AppRow>, EngineError> {
    let (kind, binding) = require_app(role)?;
    let mut conn = engine.dbhost(&state.name).await?;
    let rows = read_rows(&mut conn).await;
    let _ = conn.close().await;
    let mut rows = rows?;
    rows.retain(|r| r.kind == kind && r.binding == binding);
    rows.sort_by_key(|r| r.second);
    Ok(rows)
}

/// What the cluster says about an app role: its comment, and whether its password still works
/// (by the cluster's clock).
struct RoleState {
    name: String,
    comment: String,
    in_use: bool,
    can_login: bool,
    /// It never had a password.
    fresh: bool,
}

impl RoleState {
    fn hold(&self) -> Option<(String, i64)> {
        hold_of(&self.comment)
    }

    /// When its password was issued; 0 when the comment does not say (a role of a release
    /// before the holders).
    fn issued(&self) -> i64 {
        self.hold().map_or(0, |h| h.1)
    }
}

/// The states of the roles `names` that exist, in the order of `names`.
async fn role_states(
    engine: &PostgresEngine,
    names: &[String],
) -> Result<Vec<RoleState>, EngineError> {
    let mut admin = engine.admin().await?;
    let rows = sqlx::query(
        "select rolname::text, coalesce(pg_catalog.shobj_description(oid, 'pg_authid'), ''),
                coalesce(rolvaliduntil > pg_catalog.clock_timestamp(), false),
                rolcanlogin, rolvaliduntil is null
           from pg_catalog.pg_roles where rolname = any($1::text[])
          order by pg_catalog.array_position($1::text[], rolname::text)",
    )
    .persistent(false)
    .bind(names)
    .fetch_all(&mut *admin)
    .await
    .map_err(|e| internal("read who holds the app roles", e))?;
    Ok(rows
        .into_iter()
        .map(|r| RoleState {
            name: r.get(0),
            comment: r.get(1),
            in_use: r.get(2),
            can_login: r.get(3),
            fresh: r.get(4),
        })
        .collect())
}

/// Keeps the second role of a binding in order (part of `create_app_role`, so of every
/// repair): a row whose role was never made (a crash in between) goes. The second role, when there
/// is one.
async fn tidy_second(
    engine: &PostgresEngine,
    conn: &mut PgConnection,
    rows: &[AppRow],
    first: &AppRow,
) -> Result<Option<AppRow>, EngineError> {
    let Some(row) = rows
        .iter()
        .find(|r| r.second && r.kind == first.kind && r.binding == first.binding)
        .cloned()
    else {
        return Ok(None);
    };
    let second = row.role_name.clone();
    if can_login(engine, &second).await?.is_none() {
        sqlx::query("delete from ruum_meta.roles where role_name = $1 and binding is not null")
            .persistent(false)
            .bind(&second)
            .execute(&mut *conn)
            .await
            .map_err(|e| internal("forget a second role that was not made", e))?;
        return Ok(None);
    }
    Ok(Some(row))
}

/// Ends the sessions of each of the roles `names` whose password has ended, in every repair, so also
/// one whose login ended after the last one (backlog T-621). Postgres looks at the password only at the login. Also
/// when it is the only role of the binding, and when no password of the binding works any more: an app
/// whose instance could not be replaced in time loses its database, which is the safe side. An end
/// that fails goes to `left`.
async fn end_outlived(
    engine: &PostgresEngine,
    names: &[String],
    left: &mut Option<EngineError>,
) -> Result<(), EngineError> {
    let states = role_states(engine, names).await?;
    for ended in states.iter().filter(|s| !s.in_use && !s.fresh) {
        // Also without a session to see: a login can be in progress since before the end.
        if let Err(e) = end_sessions(engine, std::slice::from_ref(&ended.name), None).await {
            left.get_or_insert(e);
        }
    }
    Ok(())
}

// ------------------------------------------------------------------------------- passwords

/// 32 bytes of the OS RNG as hex (256 bits).
fn new_password() -> Result<String, EngineError> {
    let mut bytes = [0u8; 32];
    rand::rngs::SysRng
        .try_fill_bytes(&mut bytes)
        .map_err(|e| EngineError::Internal(format!("the OS RNG failed: {e}")))?;
    Ok(hex::encode(bytes))
}

fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(block.map(|b| b ^ 0x36));
    for p in parts {
        inner.update(p);
    }
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(block.map(|b| b ^ 0x5c));
    outer.update(inner);
    let mut out = [0u8; 32];
    out.copy_from_slice(&outer.finalize());
    out
}

/// PBKDF2-HMAC-SHA-256 with a 32-byte output (one block).
fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut u = hmac_sha256(password, &[salt, &1u32.to_be_bytes()]);
    let mut out = u;
    for _ in 1..iterations {
        u = hmac_sha256(password, &[&u]);
        for (o, x) in out.iter_mut().zip(u.iter()) {
            *o ^= x;
        }
    }
    out
}

/// The SCRAM-SHA-256 verifier of a password (RFC 5802, RFC 7677), as Postgres stores it. The
/// password is hex, so SASLprep leaves it as it is.
fn scram_verifier(password: &str) -> Result<String, EngineError> {
    use base64::Engine;
    const ITERATIONS: u32 = 4096;
    let mut salt = [0u8; 16];
    rand::rngs::SysRng
        .try_fill_bytes(&mut salt)
        .map_err(|e| EngineError::Internal(format!("the OS RNG failed: {e}")))?;
    let salted = pbkdf2_sha256(password.as_bytes(), &salt, ITERATIONS);
    let client_key = hmac_sha256(&salted, &[b"Client Key"]);
    let stored_key = Sha256::digest(client_key);
    let server_key = hmac_sha256(&salted, &[b"Server Key"]);
    let b64 = base64::engine::general_purpose::STANDARD;
    Ok(format!(
        "SCRAM-SHA-256${ITERATIONS}:{}${}:{}",
        b64.encode(salt),
        b64.encode(stored_key),
        b64.encode(server_key)
    ))
}

/// The time of the cluster, whose clock ends the passwords (a server's clock can differ).
async fn cluster_now(conn: &mut PgConnection) -> Result<OffsetDateTime, EngineError> {
    let micros: i64 =
        sqlx::query("select (extract(epoch from pg_catalog.clock_timestamp()) * 1000000)::int8")
            .persistent(false)
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| internal("read the clock of the cluster", e))?
            .get(0);
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(micros) * 1000)
        .map_err(|e| EngineError::Internal(e.to_string()))
}

/// `valid until` of a password that works for `valid_for` from `now`, and its SQL text.
fn until(
    now: OffsetDateTime,
    valid_for: Duration,
) -> Result<(OffsetDateTime, String), EngineError> {
    let at = time::Duration::try_from(valid_for.max(Duration::from_secs(1)))
        .ok()
        .and_then(|d| now.checked_add(d))
        .ok_or_else(|| EngineError::InvalidRole("the password lifetime is too long".to_string()))?;
    let text = at
        .format(&time::macros::format_description!(
            "[year]-[month]-[day] [hour]:[minute]:[second].[subsecond digits:6]+00"
        ))
        .map_err(|e| EngineError::Internal(e.to_string()))?;
    Ok((at, text))
}

/// The answer of [`role_for`].
struct Picked {
    row: AppRow,
    /// The role was emptied and gets its login back with the password.
    emptied: bool,
    /// When the newest password of the binding was issued.
    newest: i64,
}

/// The role that a new password of `holder` goes on (see "Two roles of one binding" in the
/// module docs), free of the sessions of any other holder; the second role is made when it is
/// needed.
/// `rows` are the rows of the binding, the first role first. The caller holds the lifecycle
/// lock and `state.ops`.
async fn role_for(
    engine: &PostgresEngine,
    state: &DbState,
    db: &DatabaseRef,
    rows: &[AppRow],
    holder: Uuid,
) -> Result<Picked, EngineError> {
    let first = &rows[0];
    let names: Vec<String> = rows.iter().map(|r| r.role_name.clone()).collect();
    let states = role_states(engine, &names).await?;
    // Suspended: no password for any holder, and no second role. A role between two holders has no
    // login either; it is not suspended.
    let between = |s: &RoleState| s.hold().is_some_and(|(h, _)| h == NOBODY);
    if states.iter().any(|s| !s.can_login && !between(s)) {
        return Err(EngineError::PermissionDenied(
            "app_role_suspended".to_string(),
        ));
    }
    let newest = states.iter().map(RoleState::issued).max().unwrap_or(0);
    let tag = holder_tag(holder);
    let owns = |s: &RoleState| s.hold().is_some_and(|(h, _)| h == tag);
    let own = states.iter().filter(|s| owns(s)).max_by_key(|s| s.issued());
    let found = own
        .or_else(|| states.iter().find(|s| !s.in_use))
        // Both in use by others: the newest one belongs to the version that runs now.
        .or_else(|| {
            states
                .iter()
                .min_by_key(|s| s.issued())
                .filter(|_| states.len() > 1)
        });
    let mut emptied = false;
    // The row of the role that was found, with the name that it has now.
    let mut row = found.and_then(|s| rows.iter().find(|r| r.role_name == s.name).cloned());
    if let Some(s) = found
        && !owns(s)
        && !s.fresh
    {
        let second = row.as_ref().is_some_and(|r| r.second);
        let name = empty_role(engine, state, s, second).await?;
        if let Some(row) = &mut row {
            row.role_name = name;
        }
        emptied = true;
    }
    if let Some(s) = found
        && (s.name == first.role_name || s.in_use)
    {
        return row
            .map(|row| Picked {
                row,
                emptied,
                newest,
            })
            .ok_or_else(|| EngineError::Internal("no app role to give a password".to_string()));
    }
    // The second role, made now, or not used for some time: a crash can have left it without
    // its rights, so each step runs again.
    let known = row.or_else(|| rows.iter().find(|r| r.second).cloned());
    let new = known.is_none();
    let second = known.unwrap_or_else(|| AppRow {
        role_name: second_name(&first.role_name),
        second: true,
        ..first.clone()
    });
    let mut conn = engine.dbhost(&state.name).await?;
    let result = async {
        // The row first, as for the first role.
        if new {
            insert_row(&mut conn, &second).await?;
        }
        let tenant = ident_tenant(&mut conn, db).await?;
        make_cluster_role(engine, &state.name, &second.role_name, true, tenant, true).await?;
        #[cfg(test)]
        if engine.fail_second_grant.swap(false, Ordering::SeqCst) {
            return Err(EngineError::Internal("a crash of the test".to_string()));
        }
        // What the owner gave to the first role by hand holds for the second one too.
        let mut admin = engine.admin().await?;
        run(
            &mut admin,
            "let the second app role inherit from the first",
            format!(
                "grant {} to {} with admin false, inherit true, set false",
                ident(&first.role_name),
                ident(&second.role_name)
            ),
        )
        .await?;
        drop(admin);
        grant(engine, state, &mut conn, std::slice::from_ref(&second)).await
    }
    .await;
    let _ = conn.close().await;
    result.map(|()| Picked {
        row: second,
        emptied,
        newest,
    })
}

/// Takes the role `role` of the database `state` from its holder and returns its new name: no login,
/// no password, and its sessions end. The
/// comment says so ([`NOBODY`]), and the login comes back with the password of the next holder,
/// in one transaction; after a crash in between, the next start finds the role free and goes on.
///
/// Postgres reads the password at the start of a login and looks for the role by its name at the
/// end. So a login of the holder before that is still in progress would get in once the role has its
/// login back. The new name keeps it out. The rights, the settings and the second role's place are
/// the role's, not the name's. The name in the cluster and the row change in one transaction.
///
/// `second`: whether it is the second role of its binding. The row says so from now on, because the new
/// name does not follow from the name of the first role.
async fn empty_role(
    engine: &PostgresEngine,
    state: &DbState,
    role: &RoleState,
    second: bool,
) -> Result<String, EngineError> {
    let (name, next) = (ident(&role.name), neutral_name("r_"));
    let (rest, mark) = mark_of(&role.comment);
    let base = rest.split(HOLDER).next().unwrap_or_default();
    let mut conn = engine.dbhost(&state.name).await?;
    // The second role of an earlier release is known by the name of the first one only, so its place is
    // written down before one of the two names goes.
    let taken = run(
        &mut conn,
        "take an app role from its holder",
        format!(
            "begin;\n\
             {SECOND_SQL};\n\
             update ruum_meta.roles set second = true where role_name = {derived};\n\
             alter role {name} nologin password null valid until '-infinity';\n\
             comment on role {name} is {comment};\n\
             alter role {name} rename to {new};\n\
             update ruum_meta.roles set role_name = {new_text}, second = {second} where role_name = {old};\n\
             commit",
            derived = literal(&second_name(&role.name)),
            comment = literal(&marked(&format!("{base}{HOLDER}{NOBODY} 0"), mark)),
            new = ident(&next),
            new_text = literal(&next),
            old = literal(&role.name),
        ),
    )
    .await;
    let _ = conn.close().await;
    taken?;
    #[cfg(test)]
    {
        let pause = engine.empty_pause.lock().take();
        if let Some((reached, go)) = pause {
            reached.notify_one();
            go.notified().await;
        }
    }
    end_sessions(engine, std::slice::from_ref(&next), None).await?;
    Ok(next)
}

/// `end_older_app_credentials`: passwords of the binding that were issued to others before the
/// one of `holder` work for `keep_for` at most from now. One issued after it (a newer release)
/// is not touched, and without a password of `holder` nothing changes.
pub(crate) async fn end_older(
    engine: &PostgresEngine,
    role: &RoleRef,
    holder: Uuid,
    keep_for: Duration,
) -> Result<(), EngineError> {
    require_app(role)?;
    let state = engine.resolve(role.database()).await?;
    let lock = lifecycle_lock(engine, &state.name).await?;
    let r = async {
        let _ops = state.ops.lock().await;
        let names: Vec<String> = find_all(engine, &state, role)
            .await?
            .into_iter()
            .map(|r| r.role_name)
            .collect();
        let states = role_states(engine, &names).await?;
        let tag = holder_tag(holder);
        let Some(own) = states
            .iter()
            .filter(|s| s.hold().is_some_and(|(h, _)| h == tag))
            .map(RoleState::issued)
            .max()
        else {
            return Ok(());
        };
        let now = {
            let mut admin = engine.admin().await?;
            cluster_now(&mut admin).await?
        };
        let (_, until) = until(now, keep_for)?;
        for old in states.iter().filter(|s| s.in_use && s.issued() < own) {
            let mut admin = engine.admin().await?;
            let longer: bool = sqlx::query(
                "select coalesce(rolvaliduntil > $2::text::timestamptz, true)
                   from pg_catalog.pg_roles where rolname = $1",
            )
            .persistent(false)
            .bind(&old.name)
            .bind(&until)
            .fetch_one(&mut *admin)
            .await
            .map_err(|e| internal("read the end of an app password", e))?
            .get(0);
            if longer {
                run(
                    &mut admin,
                    "end the password of an older version of an app",
                    format!(
                        "alter role {} valid until {}",
                        ident(&old.name),
                        literal(&until)
                    ),
                )
                .await?;
            }
        }
        Ok(())
    }
    .await;
    unlock(lock).await;
    r
}

/// `app_credentials` and `app_credentials_for`, under the database's lifecycle lock (Kimi run 17 B-1d, third re-check):
/// a password is never set on a role that another replica's `drop_app_role` is dropping, or
/// that another replica's `create_app_role` made again from a stale read of the list.
pub(crate) async fn credentials(
    engine: &PostgresEngine,
    role: &RoleRef,
    holder: Option<(Uuid, &dyn crate::Fence)>,
    valid_for: Duration,
) -> Result<AppCredentials, EngineError> {
    require_app(role)?;
    let state = engine.resolve(role.database()).await?;
    let lock = lifecycle_lock(engine, &state.name).await?;
    let r = credentials_locked(engine, state, role, holder, valid_for).await;
    unlock(lock).await;
    r
}

async fn credentials_locked(
    engine: &PostgresEngine,
    state: Arc<DbState>,
    role: &RoleRef,
    holder: Option<(Uuid, &dyn crate::Fence)>,
    valid_for: Duration,
) -> Result<AppCredentials, EngineError> {
    let _gate = engine.enter(&state).await?;
    let _ops = state.ops.lock().await;
    let rows = find_all(engine, &state, role).await?;
    let first = rows
        .first()
        .ok_or_else(|| EngineError::InvalidRole("no such app role".to_string()))?;
    // The database is in the trash: no password, whatever the role's own state.
    let (suspended, tenant) = {
        let mut conn = engine.dbhost(&state.name).await?;
        let r = async {
            Ok::<_, EngineError>((
                access_suspended(&mut conn).await?,
                ident_tenant(&mut conn, role.database()).await?,
            ))
        }
        .await;
        let _ = conn.close().await;
        r?
    };
    if suspended {
        return Err(EngineError::PermissionDenied(
            "app_role_suspended".to_string(),
        ));
    }
    if can_login(engine, &first.role_name).await?.is_none() {
        return Err(EngineError::InvalidRole("no such app role".to_string()));
    }
    let Picked {
        row,
        emptied,
        newest,
    } = match holder {
        Some((h, fence)) => {
            if !fence.holds().await {
                return Err(EngineError::PermissionDenied(
                    crate::HOLDER_ENDED.to_string(),
                ));
            }
            role_for(engine, &state, role.database(), &rows, h).await?
        }
        None => Picked {
            row: first.clone(),
            emptied: false,
            newest: 0,
        },
    };
    match can_login(engine, &row.role_name).await? {
        None => return Err(EngineError::InvalidRole("no such app role".to_string())),
        Some(false) if !emptied => {
            return Err(EngineError::PermissionDenied(
                "app_role_suspended".to_string(),
            ));
        }
        Some(_) => {}
    }
    let password = new_password()?;
    let verifier = scram_verifier(&password)?;
    let name = ident(&row.role_name);
    let mut admin = engine.admin().await?;
    let now = cluster_now(&mut admin).await?;
    let (valid_until, until) = until(now, valid_for)?;
    let mut sql = format!(
        "begin;\n\
         alter role {name} reset all;\n\
         alter role {name} in database {db} reset all;\n",
        db = ident(&state.name),
    );
    let (settings, limited) = settings_sql(engine, &mut admin, &row.role_name).await?;
    // Without a temp file limit one app could fill the cluster's disk (backlog D5-3): no
    // password unless the configuration says that is accepted (tests, the laptop).
    if !limited && engine.config.app_require_temp_file_limit {
        return Err(EngineError::PermissionDenied(
            "temp_file_limit_not_enforced".to_string(),
        ));
    }
    sql.push_str(&settings);
    // Who holds the password since when; the mark of a `drop_database` stays.
    let before: String = sqlx::query(
        "select coalesce(pg_catalog.shobj_description(oid, 'pg_authid'), '')
           from pg_catalog.pg_roles where rolname = $1",
    )
    .persistent(false)
    .bind(&row.role_name)
    .fetch_one(&mut *admin)
    .await
    .map_err(|e| internal("read the comment of an app role", e))?
    .get(0);
    let holder = holder.map(|(h, _)| holder_tag(h));
    let issued = ((now.unix_timestamp_nanos() / 1000) as i64).max(newest.saturating_add(1));
    let comment = role_comment(
        &tenant_tag(tenant),
        row.second,
        holder.as_deref().map(|h| (h, issued)),
    );
    sql.push_str(&format!(
        "comment on role {name} is {};\n",
        literal(&marked(&comment, mark_of(&before).1))
    ));
    sql.push_str(&format!(
        "alter role {name} {login}password {pw} valid until {until};\ncommit;",
        login = if emptied { "login " } else { "" },
        pw = literal(&verifier),
        until = literal(&until),
    ));
    if let Err(e) = sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&mut *admin)
        .await
    {
        // The error text never holds the statement (only the server's message and code).
        let _ = run(&mut admin, "rollback", "rollback".to_string()).await;
        return Err(internal("set the app role's password", e));
    }
    drop(admin);
    // The address apps reach (card B-1d): the setting, else the engine's own address.
    let options = engine.config.connect_options();
    let host = engine
        .config
        .app_host
        .clone()
        .unwrap_or_else(|| options.get_host().to_string());
    let port = engine.config.app_port.unwrap_or_else(|| options.get_port());
    Ok(AppCredentials::new(
        row.role_name,
        state.name.clone(),
        host,
        port,
        valid_until,
        password,
    ))
}

// ------------------------------------------------------------------------- the end of a role

/// Ends the sessions of `names` (or only cancels their statements). `ruum_dbhost` takes `INHERIT`
/// membership in the roles for the one transaction of the call (a role's backends may be
/// signalled with its privileges). Returns how many were signalled.
pub(crate) async fn signal(
    engine: &PostgresEngine,
    names: &[String],
    database: Option<&str>,
    terminate: bool,
) -> Result<usize, EngineError> {
    if names.is_empty() {
        return Ok(0);
    }
    let _membership = engine.membership.lock().await;
    let mut admin = engine.admin().await?;
    let list: Vec<String> = names.iter().map(|n| ident(n)).collect();
    let func = if terminate {
        "pg_catalog.pg_terminate_backend(pid, 5000)"
    } else {
        "pg_catalog.pg_cancel_backend(pid)"
    };
    let result = async {
        run(
            &mut admin,
            "take the app roles' privileges",
            format!(
                "begin; grant {} to ruum_dbhost with inherit true, set false",
                list.join(", ")
            ),
        )
        .await?;
        let n: i64 = sqlx::query(sqlx::AssertSqlSafe(format!(
            "select count(*) filter (where {func}) from pg_catalog.pg_stat_activity
              where usename = any($1::text[]) and ($2::text is null or datname = $2)
                and pid <> pg_catalog.pg_backend_pid()"
        )))
        .persistent(false)
        .bind(names)
        .bind(database)
        .fetch_one(&mut *admin)
        .await
        .map_err(|e| internal("signal the app role's sessions", e))?
        .get(0);
        run(
            &mut admin,
            "give the app roles' privileges back",
            format!("revoke {} from ruum_dbhost; commit", list.join(", ")),
        )
        .await?;
        Ok(n.max(0) as usize)
    }
    .await;
    if result.is_err() {
        let _ = run(&mut admin, "rollback", "rollback".to_string()).await;
    }
    result
}

/// How many sessions of `names` (in `database`, or anywhere) are running.
async fn live_sessions(
    engine: &PostgresEngine,
    names: &[String],
    database: Option<&str>,
) -> Result<i64, EngineError> {
    let mut admin = engine.admin().await?;
    let row = sqlx::query(
        "select count(*) from pg_catalog.pg_stat_activity
          where usename = any($1::text[]) and ($2::text is null or datname = $2)
            and pid <> pg_catalog.pg_backend_pid()",
    )
    .persistent(false)
    .bind(names)
    .bind(database)
    .fetch_one(&mut *admin)
    .await
    .map_err(|e| internal("count the app role's sessions", e))?;
    Ok(row.get(0))
}

/// The backends that are logging in: they hold locks (each one the lock of its own start) and
/// `pg_stat_activity` has no row for them. The locks are read first: a login that ends between
/// the two reads is then in `pg_stat_activity`. `true` next to a backend: it is past the check of
/// its role (Postgres asks for the lock of the database after that check, and keeps it to the end of
/// the login).
///
/// This rests on Postgres 17, which makes the row at the end of the login. A row without a user is
/// a process of the server there (an autovacuum worker holds locks too, for minutes), never a
/// login, and `ruum_dbhost` cannot read its `backend_type`. A later version may show a login before
/// its end: look at this again before the data cluster moves to one.
pub(super) async fn logins(engine: &PostgresEngine) -> Result<Vec<(i32, bool)>, EngineError> {
    let mut admin = engine.admin().await?;
    let locks = sqlx::query(
        "select pid, coalesce(pg_catalog.bool_or(locktype = 'object'
                    and classid = 'pg_catalog.pg_database'::pg_catalog.regclass), false)
           from pg_catalog.pg_locks
          where pid is not null and pid <> pg_catalog.pg_backend_pid() group by pid",
    )
    .persistent(false)
    .fetch_all(&mut *admin)
    .await
    .map_err(|e| internal("read the logins in progress", e))?;
    let shown: Vec<i32> =
        sqlx::query("select pid from pg_catalog.pg_stat_activity where pid is not null")
            .persistent(false)
            .fetch_all(&mut *admin)
            .await
            .map_err(|e| internal("read the sessions", e))?
            .into_iter()
            .map(|r| r.get(0))
            .collect();
    Ok(locks
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .filter(|(pid, _)| !shown.contains(pid))
        .collect())
}

/// Ends the backends of `pids` that log in as one of `names`, and returns them. Whose login it is
/// shows only in Postgres's own check: a role without other memberships may signal its own
/// backends and nobody else's. So the call acts as each role in turn (`SET ROLE`, inside the one
/// transaction that also takes the membership), and a refusal (42501) means another role's login.
/// The second role of a binding inherits the first one's rights ([`role_for`]), so for the
/// transaction it does not: the end of an old version never ends a login of the new one.
async fn end_logins(
    engine: &PostgresEngine,
    names: &[String],
    pids: &[i32],
) -> Result<Vec<i32>, EngineError> {
    if pids.is_empty() {
        return Ok(Vec::new());
    }
    let _membership = engine.membership.lock().await;
    let mut admin = engine.admin().await?;
    let list = names
        .iter()
        .map(|n| ident(n))
        .collect::<Vec<_>>()
        .join(", ");
    let result = async {
        run(
            &mut admin,
            "take the app roles' logins",
            format!("begin; grant {list} to ruum_dbhost with inherit false, set true"),
        )
        .await?;
        let mut ours = Vec::new();
        for name in names {
            let inherited: Vec<String> = sqlx::query_scalar(
                "select r.rolname::text from pg_catalog.pg_auth_members m
                   join pg_catalog.pg_roles r on r.oid = m.roleid
                  where m.inherit_option
                    and m.member = (select oid from pg_catalog.pg_roles where rolname = $1)
                    and m.grantor = (select oid from pg_catalog.pg_roles
                                      where rolname = current_user)",
            )
            .persistent(false)
            .bind(name)
            .fetch_all(&mut *admin)
            .await
            .map_err(|e| internal("read the memberships of the app role", e))?;
            let inherit = |on: bool| -> String {
                inherited
                    .iter()
                    .map(|of| format!("grant {} to {} with inherit {on};", ident(of), ident(name)))
                    .collect()
            };
            run(&mut admin, "act for the app role alone", inherit(false)).await?;
            run(
                &mut admin,
                "act as the app role",
                format!("set local role {}; savepoint login", ident(name)),
            )
            .await?;
            for pid in pids {
                let ended = sqlx::query("select pg_catalog.pg_terminate_backend($1)")
                    .persistent(false)
                    .bind(pid)
                    .fetch_one(&mut *admin)
                    .await;
                match ended {
                    Ok(row) if row.get::<bool, _>(0) => ours.push(*pid),
                    Ok(_) => {}
                    Err(e) if sqlstate(&e).as_deref() == Some("42501") => {
                        run(
                            &mut admin,
                            "go on after another role's login",
                            "rollback to savepoint login".to_string(),
                        )
                        .await?;
                    }
                    Err(e) => return Err(internal("end a login of the app role", e)),
                }
            }
            run(&mut admin, "act as ruum_dbhost", "reset role".to_string()).await?;
            run(
                &mut admin,
                "give the app role its memberships back",
                inherit(true),
            )
            .await?;
        }
        run(
            &mut admin,
            "give the app roles' logins back",
            format!("revoke {list} from ruum_dbhost; commit"),
        )
        .await?;
        Ok(ours)
    }
    .await;
    if result.is_err() {
        let _ = run(&mut admin, "rollback", "rollback".to_string()).await;
    }
    result
}

/// How long [`end_sessions`] goes on before it fails.
const END_WAIT: Duration = Duration::from_secs(12);

/// How long [`end_sessions`] looks at a login that is not yet past the check of its role. While the
/// role stays `NOLOGIN`, Postgres refuses such a login, however slow
/// its client is; the time is for one that read the role just before and has not taken its name
/// yet: a few instructions in the server, with no wait and nothing that a client can stretch.
/// Postgres answers the same for both, and a login may stay open for a minute without a password, so the
/// end of a role does not fail for it: any client could then keep every role from ending.
const CHECK_WAIT: Duration = Duration::from_secs(2);

/// Ends the sessions of `names` and checks that none is left (a new transaction each time:
/// `pg_stat_activity` is a snapshot per transaction), again and again until none is, or fails after
/// [`END_WAIT`]: a caller never reports an app role suspended or dropped while one of its
/// sessions still runs. The caller has committed `NOLOGIN` before (card T-508).
///
/// The repair also calls it for a role whose password has ended, each time.
///
/// `pg_stat_activity` shows a session at the end of its login only. A login that passed the check of
/// its role before `NOLOGIN` is in no list until then. So the logins in progress at the start count as sessions until each one is
/// gone, shown, or known to be another role's. A login that begins later finds `NOLOGIN`, for as
/// long as the role keeps it.
pub(crate) async fn end_sessions(
    engine: &PostgresEngine,
    names: &[String],
    database: Option<&str>,
) -> Result<(), EngineError> {
    if names.is_empty() {
        return Ok(());
    }
    #[cfg(test)]
    if engine.fail_end.load(Ordering::SeqCst) {
        return Err(EngineError::Internal("the end failed by the test".into()));
    }
    let start = std::time::Instant::now();
    let mut open: Option<Vec<i32>> = None;
    loop {
        let now = logins(engine).await?;
        let mut pending: Vec<i32> = Vec::new();
        match &open {
            // Most logins end by themselves before the second look.
            None => pending.extend(now.into_iter().map(|(p, _)| p)),
            Some(open) => {
                let last = start.elapsed() >= CHECK_WAIT;
                let (ready, waiting): (Vec<_>, Vec<_>) = now
                    .into_iter()
                    .filter(|(p, _)| open.contains(p))
                    .partition(|(_, checked)| *checked || last);
                let ready: Vec<i32> = ready.into_iter().map(|(p, _)| p).collect();
                // What is not ours here is the login of another role.
                pending.extend(end_logins(engine, names, &ready).await?);
                pending.extend(waiting.into_iter().map(|(p, _)| p));
            }
        }
        // Counted after the logins: one that ended meanwhile is a session now.
        if live_sessions(engine, names, database).await? > 0 {
            signal(engine, names, database, true).await?;
        } else if pending.is_empty() {
            return Ok(());
        }
        if start.elapsed() >= END_WAIT {
            return Err(EngineError::Internal(
                "a session of an app role did not end".to_string(),
            ));
        }
        open = Some(pending);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// `suspend_app_role` and `resume_app_role`, under the database's lifecycle lock (the same lock
/// as credential give-out). A role of a database whose apps are suspended (in the trash) is not
/// resumed alone: [`set_access`] resumes them all.
pub(crate) async fn set_login(
    engine: &PostgresEngine,
    role: &RoleRef,
    login: bool,
) -> Result<(), EngineError> {
    require_app(role)?;
    let state = engine.resolve(role.database()).await?;
    let lock = lifecycle_lock(engine, &state.name).await?;
    let r = set_login_locked(engine, &state, role, login).await;
    unlock(lock).await;
    r
}

async fn set_login_locked(
    engine: &PostgresEngine,
    state: &DbState,
    role: &RoleRef,
    login: bool,
) -> Result<(), EngineError> {
    let _ops = state.ops.lock().await;
    let mut names = Vec::new();
    for row in find_all(engine, state, role).await? {
        if can_login(engine, &row.role_name).await?.is_some() {
            names.push(row.role_name);
        }
    }
    if names.is_empty() {
        return Ok(());
    }
    if login {
        let mut conn = engine.dbhost(&state.name).await?;
        let suspended = access_suspended(&mut conn).await;
        let _ = conn.close().await;
        if suspended? {
            return Err(EngineError::PermissionDenied(
                "app_role_suspended".to_string(),
            ));
        }
    }
    let mut sql: String = names
        .iter()
        .map(|n| {
            format!(
                "alter role {} {};\n",
                ident(n),
                if login { "login" } else { "nologin" }
            )
        })
        .collect();
    if !login {
        // A role that a crash left between two holders ([`empty_role`]) is suspended from now on, as
        // the others: without that note, a role without a login is a suspended one.
        for s in role_states(engine, &names).await? {
            let (rest, mark) = mark_of(&s.comment);
            if s.hold().is_some_and(|(h, _)| h == NOBODY) {
                let base = rest.split(HOLDER).next().unwrap_or_default();
                sql.push_str(&format!(
                    "comment on role {} is {};\n",
                    ident(&s.name),
                    literal(&marked(base, mark))
                ));
            }
        }
    }
    let mut admin = engine.admin().await?;
    run(&mut admin, "suspend or resume the app role", sql).await?;
    drop(admin);
    if !login {
        end_sessions(engine, &names, None).await?;
    }
    Ok(())
}

/// The roles that an object of the database of `conn` depends on (owners, rights, default
/// privileges, policies; `pg_shdepend`) and that are neutral role names (`r_` + 16 hex) other
/// than `keep`: in a copy, the source's app roles (and any role a grant of the source named).
pub(crate) async fn foreign_roles(
    conn: &mut PgConnection,
    keep: &[String],
) -> Result<Vec<String>, EngineError> {
    let rows = sqlx::query(
        "select distinct r.rolname::text
           from pg_catalog.pg_shdepend d
           join pg_catalog.pg_roles r on r.oid = d.refobjid
          where d.dbid = (select oid from pg_catalog.pg_database
                           where datname = pg_catalog.current_database())
            and d.refclassid = 'pg_catalog.pg_authid'::pg_catalog.regclass
            and r.rolname ~ '^r_[0-9a-f]{16}$'
            and not (r.rolname = any($1::text[]))
          order by 1",
    )
    .persistent(false)
    .bind(keep)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the foreign roles of the database", e))?;
    Ok(rows.into_iter().map(|r| r.get(0)).collect())
}

/// Takes the roles `names` out of the policies of the database of `conn`: a policy that names
/// only them is dropped (it gave or restricted only them), else they leave its role list.
async fn strip_policies(conn: &mut PgConnection, names: &[String]) -> Result<(), EngineError> {
    let rows = sqlx::query(
        "select pg_catalog.format('%I', p.polname), c.oid::pg_catalog.regclass::text,
                coalesce((select pg_catalog.array_agg(pg_catalog.quote_ident(r.rolname) order by r.rolname)
                            from pg_catalog.unnest(p.polroles) o
                            join pg_catalog.pg_roles r on r.oid = o
                           where not (r.rolname = any($1::text[]))), '{}'::text[]),
                0 = any(p.polroles)
           from pg_catalog.pg_policy p
           join pg_catalog.pg_class c on c.oid = p.polrelid
          where exists (select 1 from pg_catalog.unnest(p.polroles) o
                          join pg_catalog.pg_roles r on r.oid = o
                         where r.rolname = any($1::text[]))",
    )
    .persistent(false)
    .bind(names)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the policies of the roles", e))?;
    for row in rows {
        let policy: String = row.get(0);
        let table: String = row.get(1);
        let mut keep: Vec<String> = row.get(2);
        if row.get::<bool, _>(3) {
            keep.push("public".to_string());
        }
        let sql = if keep.is_empty() {
            format!("drop policy {policy} on {table}")
        } else {
            format!("alter policy {policy} on {table} to {}", keep.join(", "))
        };
        run(conn, "take a role out of a policy", sql).await?;
    }
    Ok(())
}

/// Brings the default privileges that `names` own (`ALTER DEFAULT PRIVILEGES` without `FOR
/// ROLE`, which any role may run for itself) back to the built-in defaults, so no row of
/// `pg_default_acl` names them. [`revoke_old_rights`] has revoked every grantee already; a
/// global row is gone once it equals the built-in default again. Needs the privileges of each
/// role.
async fn clear_default_acl(conn: &mut PgConnection, names: &[String]) -> Result<(), EngineError> {
    let rows = sqlx::query(
        "select r.rolname::text, d.defaclobjtype::text
           from pg_catalog.pg_default_acl d
           join pg_catalog.pg_roles r on r.oid = d.defaclrole
          where r.rolname = any($1::text[]) and d.defaclnamespace = 0",
    )
    .persistent(false)
    .bind(names)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the default privileges of the roles", e))?;
    for row in rows {
        let role = ident(&row.get::<String, _>(0));
        let target = format!("alter default privileges for role {role}");
        let sql = match row.get::<String, _>(1).as_str() {
            "r" => format!("{target} grant all on tables to {role}"),
            "S" => format!("{target} grant all on sequences to {role}"),
            "f" => format!(
                "{target} grant all on functions to {role}; \
                 {target} grant execute on functions to public"
            ),
            "T" => format!(
                "{target} grant all on types to {role}; {target} grant usage on types to public"
            ),
            "n" => format!("{target} grant all on schemas to {role}"),
            other => {
                return Err(EngineError::Internal(format!(
                    "a default privilege of an unknown object type ({other})"
                )));
            }
        };
        run(conn, "reset a default privilege", sql).await?;
    }
    Ok(())
}

/// Takes every object, right, default privilege and policy of `names` out of the database of
/// `conn` (a `ruum_dbhost` connection inside a transaction). What they own (a large object a
/// superuser gave them: the cluster set-up keeps `lo_create` from them) goes to `owner`, the role that owns the
/// database's objects now, with `REASSIGN OWNED`. `ruum_dbhost` takes `INHERIT` membership in
/// `names` and, unless `owner_held` (the hand-over of a copy holds it already), `INHERIT` and
/// `SET` in `owner` for this transaction only (granted and revoked here, so a rollback takes
/// the grant back too). Fails when anything of the database still depends on one of `names`.
/// The caller holds `engine.membership`.
pub(crate) async fn strip_in_tx(
    conn: &mut PgConnection,
    owner: &str,
    owner_held: bool,
    names: &[String],
) -> Result<(), EngineError> {
    if names.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = names.iter().map(|n| ident(n)).collect();
    let mut grant = format!(
        "grant {} to ruum_dbhost with inherit true, set false",
        list.join(", ")
    );
    let mut members = list.clone();
    if !owner_held {
        grant.push_str(&format!(
            ";\ngrant {} to ruum_dbhost with inherit true, set true",
            ident(owner)
        ));
        members.push(ident(owner));
    }
    run(
        conn,
        "take the privileges of the owner and the roles",
        grant,
    )
    .await?;
    run(
        conn,
        "give what the roles own to the owner",
        format!("reassign owned by {} to {}", list.join(", "), ident(owner)),
    )
    .await?;
    let roles: Vec<EngineRole> = names
        .iter()
        .map(|n| EngineRole {
            kind: RoleKind::AppRead,
            binding: None,
            role_name: n.clone(),
        })
        .collect();
    revoke_old_rights(conn, &roles).await?;
    strip_policies(conn, names).await?;
    clear_default_acl(conn, names).await?;
    run(
        conn,
        "give the privileges back",
        format!("revoke {} from ruum_dbhost", members.join(", ")),
    )
    .await?;
    let left = leftover_dependencies(conn, &roles).await?;
    if left > 0 {
        return Err(EngineError::Internal(format!(
            "{left} objects of the database still depend on a role that leaves it"
        )));
    }
    Ok(())
}

/// `drop_app_role`, under the database's lifecycle lock (Kimi run 17 B-1d, third re-check):
/// without it, another replica's `create_app_role` that read the list before this drop made the
/// role again under the same name after it, with no row in `ruum_meta.roles`, so no later drop
/// by binding found it.
pub(crate) async fn drop_role(engine: &PostgresEngine, role: &RoleRef) -> Result<(), EngineError> {
    require_app(role)?;
    let state = engine.resolve(role.database()).await?;
    let lock = lifecycle_lock(engine, &state.name).await?;
    let r = drop_role_locked(engine, state, role).await;
    unlock(lock).await;
    r
}

async fn drop_role_locked(
    engine: &PostgresEngine,
    state: Arc<DbState>,
    role: &RoleRef,
) -> Result<(), EngineError> {
    let _gate = engine.enter(&state).await?;
    let _ops = state.ops.lock().await;
    // The second role of the binding first: the first one names it.
    for row in find_all(engine, &state, role).await?.into_iter().rev() {
        drop_one(engine, &state, row.role_name).await?;
    }
    Ok(())
}

/// Drops one app role of the database and its row (the caller holds the locks of
/// [`drop_role_locked`]).
async fn drop_one(
    engine: &PostgresEngine,
    state: &DbState,
    name: String,
) -> Result<(), EngineError> {
    if can_login(engine, &name).await?.is_some() {
        let mut admin = engine.admin().await?;
        run(
            &mut admin,
            "refuse logins of the app role",
            format!("alter role {} nologin", ident(&name)),
        )
        .await?;
        drop(admin);
        end_sessions(engine, std::slice::from_ref(&name), None).await?;
        let drop_sql = format!(
            "revoke connect, temporary on database {db} from {r};\n\
             drop role if exists {r}",
            db = ident(&state.name),
            r = ident(&name)
        );
        let mut dropped = false;
        for _ in 0..DROP_ATTEMPTS {
            // Its rights in the database (as the owner and as the role itself).
            {
                let _membership = engine.membership.lock().await;
                let mut conn = engine.dbhost(&state.name).await?;
                let r = async {
                    run(&mut conn, "begin", "begin".to_string()).await?;
                    strip_in_tx(
                        &mut conn,
                        state.meta.role(RoleKind::Owner),
                        false,
                        std::slice::from_ref(&name),
                    )
                    .await?;
                    run(&mut conn, "commit", "commit".to_string()).await
                }
                .await;
                let _ = conn.close().await;
                r?;
            }
            // Its rights in the restore points of the database (snapshot databases), and any
            // right that another database's owner gave it (a grant or a policy may name any
            // role).
            let points = restore_points(engine, &state.name).await?;
            for other in dependent_databases(engine, &name, &state.name).await? {
                if points.iter().any(|(_, _, s)| *s == other) {
                    strip_snapshot(engine, state, &other, &name).await?;
                } else {
                    strip_elsewhere(engine, &other, &name).await?;
                }
            }
            if try_drop(engine, drop_sql.clone()).await? {
                dropped = true;
                break;
            }
        }
        if !dropped {
            return Err(still_depends());
        }
    }
    // The row last: a crash before this leaves a row whose role is gone, dropped again later.
    let mut conn = engine.dbhost(&state.name).await?;
    let r = sqlx::query("delete from ruum_meta.roles where role_name = $1 and binding is not null")
        .persistent(false)
        .bind(&name)
        .execute(&mut conn)
        .await
        .map_err(|e| internal("delete the app role's row", e));
    let _ = conn.close().await;
    r.map(|_| ())
}

/// Drops the app roles `names` of a database that `drop_database` has dropped (with its
/// restore points): each leaves every other database that names it ([`strip_elsewhere`]), then
/// `DROP ROLE`. Goes on after a failure and returns the first one.
async fn drop_orphans(engine: &PostgresEngine, names: &[String]) -> Result<(), EngineError> {
    let mut first = None;
    for name in names {
        let r = async {
            for _ in 0..DROP_ATTEMPTS {
                for other in dependent_databases(engine, name, "").await? {
                    strip_elsewhere(engine, &other, name).await?;
                }
                if try_drop(engine, format!("drop role if exists {}", ident(name))).await? {
                    return Ok(());
                }
            }
            Err(still_depends())
        }
        .await;
        if let Err(e) = r
            && first.is_none()
        {
            first = Some(e);
        }
    }
    first.map_or(Ok(()), Err)
}

/// The error when every try of [`DROP_ATTEMPTS`] met a dependency that came back.
fn still_depends() -> EngineError {
    EngineError::Internal(format!(
        "drop the app role: a dependency came back after each of {DROP_ATTEMPTS} strips (2BP01)"
    ))
}

/// Runs the `DROP ROLE` statement `sql` of an app role (with the statements before it, in one
/// implicit transaction). `Ok(false)` when an object still depends on the role (2BP01): a right
/// given to it again after the strip; the caller strips again.
async fn try_drop(engine: &PostgresEngine, sql: String) -> Result<bool, EngineError> {
    #[cfg(test)]
    before_drop_hook(engine).await?;
    let mut admin = engine.admin().await?;
    match sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&mut *admin)
        .await
    {
        Ok(_) => Ok(true),
        Err(e) if sqlstate(&e).as_deref() == Some("2BP01") => Ok(false),
        Err(e) => Err(internal("drop the app role", e)),
    }
}

/// Tests only: runs the script of [`PostgresEngine::before_role_drop`] as the owner of its
/// database, once per call while its count lasts.
#[cfg(test)]
async fn before_drop_hook(engine: &PostgresEngine) -> Result<(), EngineError> {
    let job = {
        let mut slot = engine.before_role_drop.lock();
        match slot.as_mut() {
            Some((db, sql, n)) if *n > 0 => {
                *n -= 1;
                Some((db.clone(), sql.clone()))
            }
            _ => None,
        }
    };
    let Some((db, sql)) = job else {
        return Ok(());
    };
    let state = engine.resolve(&db).await?;
    let (mut owner, _) = engine.pool(&state, RoleKind::Owner).open(engine).await?;
    let r = sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&mut owner)
        .await
        .map(|_| ())
        .map_err(|e| internal("run the script before DROP ROLE", e));
    let _ = owner.close().await;
    r
}

/// Marks the roles `names` of `database`, which `drop_database` is about to drop: a comment
/// on each role names the database ([`DROPPED_WITH`]). The comment is in the shared catalog, so
/// a retried `drop_database` still finds the roles after the database and its `ruum_meta.roles`
/// are gone ([`drop_marked`]). Only `ruum_dbhost` (with `ADMIN` on the role) can set it. A
/// mark stays when the drop fails: it does nothing while the database exists, and taking it off
/// could erase the mark of another process's try that dropped the database. `platform` holds the
/// step 2 roles of the database: another database's owner can name them in a grant too (backlog
/// D5-13), so they go the same way. What the comment of an app role said before stays in front of the
/// mark ([`marked`]): at least the tag of `tenant`.
pub(crate) async fn mark_for_drop(
    engine: &PostgresEngine,
    database: &str,
    tenant: Uuid,
    names: &[String],
    platform: &[EngineRole],
) -> Result<(), EngineError> {
    let mut sql = String::new();
    let mut mark = |name: &str, text: &str| {
        let (name, text) = (ident(name), literal(text));
        sql.push_str(&format!("comment on role {name} is {text};\n"));
    };
    let tag = tenant_tag(tenant);
    for role in role_states(engine, names).await? {
        let rest = match mark_of(&role.comment).0 {
            "" => tag.as_str(),
            rest => rest,
        };
        mark(&role.name, &marked(rest, Some(database)));
    }
    let step_2: Vec<String> = platform.iter().map(|r| r.role_name.clone()).collect();
    for role in role_states(engine, &step_2).await? {
        mark(
            &role.name,
            &format!("{DROPPED_WITH}{database}{PLATFORM_ROLE}"),
        );
    }
    if sql.is_empty() {
        return Ok(());
    }
    let mut admin = engine.admin().await?;
    run(&mut admin, "mark the app roles of a dropped database", sql).await
}

/// Sets the connection limit of the app roles `names` of a dropped database to 0: a role that
/// another database still holds back no longer counts against the app budget ([`budget`] sums
/// positive limits only). Goes on after a failure and returns the first one.
async fn release_connections(engine: &PostgresEngine, names: &[String]) -> Result<(), EngineError> {
    let mut first = None;
    for name in names {
        let r = async {
            if can_login(engine, name).await?.is_none() {
                return Ok(());
            }
            let mut admin = engine.admin().await?;
            run(
                &mut admin,
                "take a dropped app role out of the budget",
                format!("alter role {} connection limit 0", ident(name)),
            )
            .await
        }
        .await;
        if let Err(e) = r
            && first.is_none()
        {
            first = Some(e);
        }
    }
    first.map_or(Ok(()), Err)
}

/// Drops the roles that a `drop_database` of `database` marked
/// ([`mark_for_drop`]), once `database` is gone: no login (a resume of another replica may have
/// let it in again), out of the budget, then [`drop_orphans`]. While the database exists a
/// mark does nothing.
pub(crate) async fn drop_marked(
    engine: &PostgresEngine,
    database: &str,
) -> Result<(), EngineError> {
    let mut admin = engine.admin().await?;
    let names: Vec<String> = sqlx::query(
        "select r.rolname::text
           from pg_catalog.pg_roles r,
                lateral (select pg_catalog.shobj_description(r.oid, 'pg_authid') as text) c
          where r.rolname ~ '^r_[0-9a-f]{16}$'
            and (c.text in ($1, $1 || $3) or pg_catalog.split_part(c.text, $4, 2) = $2)
            and not exists (select 1 from pg_catalog.pg_database where datname = $2)
          order by c.text = $1 || $3, 1",
    )
    .persistent(false)
    .bind(format!("{DROPPED_WITH}{database}"))
    .bind(database)
    .bind(PLATFORM_ROLE)
    .bind(APP_DROPPED_WITH)
    .fetch_all(&mut *admin)
    .await
    .map_err(|e| internal("read the marked app roles of a dropped database", e))?
    .into_iter()
    .map(|r| r.get(0))
    .collect();
    drop(admin);
    if names.is_empty() {
        return Ok(());
    }
    refuse_logins(engine, &names).await?;
    // Out of the budget first: a role that stays (the drop fails again) holds back nothing.
    let _ = release_connections(engine, &names).await;
    drop_orphans(engine, &names).await
}

/// Refuses logins of the app roles `names` and ends their sessions (`drop_database`, before its
/// drain). A role that is gone is no error.
pub(crate) async fn refuse_logins(
    engine: &PostgresEngine,
    names: &[String],
) -> Result<(), EngineError> {
    let mut live = Vec::new();
    for name in names {
        if can_login(engine, name).await?.is_some() {
            live.push(name.clone());
        }
    }
    if live.is_empty() {
        return Ok(());
    }
    let sql: String = live
        .iter()
        .map(|n| format!("alter role {} nologin;\n", ident(n)))
        .collect();
    let mut admin = engine.admin().await?;
    run(&mut admin, "refuse logins of the app roles", sql).await?;
    drop(admin);
    end_sessions(engine, &live, None).await
}

/// Takes the app role `name` out of `database`, a database of the engine that is not the
/// role's own and not one of its restore points: another database's owner granted it a right
/// or named it in a policy (a role name is readable in `pg_roles`). [`strip_in_tx`] with that
/// database's owner (from its `ruum_meta.roles`) removes such grants, policy entries and
/// default privileges; the role owns nothing there (it cannot connect), and the call fails
/// closed if it does. A database the engine does not manage (not a neutral name or
/// not owned by `ruum_dbhost`) is an error. A closed database is waited for 2 seconds (a
/// drain is short); one that stays closed is opened for the strip and closed again only when its
/// mark says that it is a restore point ([`super::copy::RESTORE_POINT`], checked again inside).
/// Any other one is a live database that its own drain closed: it is never touched (backlog D5-13,
/// review-d5-2 N1), and the call fails with `NotReady` (try again).
async fn strip_elsewhere(
    engine: &PostgresEngine,
    database: &str,
    name: &str,
) -> Result<(), EngineError> {
    let read = || async {
        let mut admin = engine.admin().await?;
        let row = sqlx::query(
            "select d.datallowconn, d.datdba = (select oid from pg_catalog.pg_roles
                                                  where rolname = current_user),
                    coalesce(pg_catalog.shobj_description(d.oid, 'pg_database') = $2, false)
               from pg_catalog.pg_database d where d.datname = $1",
        )
        .persistent(false)
        .bind(database)
        .bind(super::copy::RESTORE_POINT)
        .fetch_optional(&mut *admin)
        .await
        .map_err(|e| internal("read a database that names the app role", e))?;
        Ok::<_, EngineError>(row.map(|r| {
            (
                r.get::<bool, _>(0),
                r.get::<bool, _>(1),
                r.get::<bool, _>(2),
            )
        }))
    };
    let Some((mut open, ours, mut restore_point)) = read().await? else {
        return Ok(());
    };
    if !ours || !super::is_db_name(database) {
        return Err(EngineError::Internal(
            "an app role has rights in a database the engine does not manage".to_string(),
        ));
    }
    for _ in 0..10 {
        if open {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        match read().await? {
            Some((o, _, p)) => (open, restore_point) = (o, p),
            None => return Ok(()),
        }
    }
    let opened = !open;
    if opened && !restore_point {
        return Err(EngineError::NotReady);
    }
    if opened {
        set_allow_connections(engine, database, true).await?;
    }
    let result = async {
        let _membership = engine.membership.lock().await;
        let mut conn = engine.dbhost(database).await?;
        let r = async {
            run(&mut conn, "begin", "begin".to_string()).await?;
            if opened {
                let state: Option<String> =
                    sqlx::query("select state from ruum_meta.ident where id = 1")
                        .persistent(false)
                        .fetch_optional(&mut conn)
                        .await
                        .map_err(|e| internal("read a closed database", e))?
                        .map(|r| r.get(0));
                if state.as_deref() != Some("snapshot") {
                    return Err(EngineError::NotReady);
                }
            }
            let owned: i64 = sqlx::query(
                "select count(*) from pg_catalog.pg_shdepend
                  where dbid = (select oid from pg_catalog.pg_database
                                 where datname = pg_catalog.current_database())
                    and refclassid = 'pg_catalog.pg_authid'::pg_catalog.regclass
                    and refobjid = (select oid from pg_catalog.pg_roles where rolname = $1)
                    and deptype = 'o'",
            )
            .persistent(false)
            .bind(name)
            .fetch_one(&mut conn)
            .await
            .map_err(|e| internal("look for objects of the app role", e))?
            .get(0);
            if owned > 0 {
                return Err(EngineError::Internal(
                    "an app role owns objects in a database that is not its own".to_string(),
                ));
            }
            // The other database's owner (its grants and policies are revoked with its
            // rights; `ruum_dbhost` holds them for this transaction only).
            let owner: Option<String> = sqlx::query(
                "select role_name from ruum_meta.roles where kind = 'owner' and binding is null",
            )
            .persistent(false)
            .fetch_optional(&mut conn)
            .await
            .map_err(|e| internal("read the owner of another database", e))?
            .map(|r| r.get(0));
            let Some(owner) = owner else {
                return Err(EngineError::Internal(
                    "an app role has rights in a database without an owner role".to_string(),
                ));
            };
            strip_in_tx(&mut conn, &owner, false, &[name.to_string()]).await?;
            run(&mut conn, "commit", "commit".to_string()).await
        }
        .await;
        let _ = conn.close().await;
        r
    }
    .await;
    if opened {
        let closed = set_allow_connections(engine, database, false).await;
        result?;
        return closed;
    }
    result
}

/// The databases other than `own` in which something depends on the role `name`
/// (`pg_shdepend` is shared, so the admin connection sees every database).
async fn dependent_databases(
    engine: &PostgresEngine,
    name: &str,
    own: &str,
) -> Result<Vec<String>, EngineError> {
    let mut admin = engine.admin().await?;
    let rows = sqlx::query(
        "select distinct d.datname::text
           from pg_catalog.pg_shdepend s
           join pg_catalog.pg_database d on d.oid = s.dbid
          where s.refclassid = 'pg_catalog.pg_authid'::pg_catalog.regclass
            and s.refobjid = (select oid from pg_catalog.pg_roles where rolname = $1)
            and d.datname <> $2
          order by 1",
    )
    .persistent(false)
    .bind(name)
    .bind(own)
    .fetch_all(&mut *admin)
    .await
    .map_err(|e| internal("list the databases that depend on the app role", e))?;
    Ok(rows.into_iter().map(|r| r.get(0)).collect())
}

/// Takes the app role `name` out of a snapshot database of `state` (closed to connections
/// again afterwards, also on failure).
async fn strip_snapshot(
    engine: &PostgresEngine,
    state: &DbState,
    snapshot: &str,
    name: &str,
) -> Result<(), EngineError> {
    set_allow_connections(engine, snapshot, true).await?;
    let result = async {
        let _membership = engine.membership.lock().await;
        let mut conn = engine.dbhost(snapshot).await?;
        let r = async {
            run(&mut conn, "begin", "begin".to_string()).await?;
            strip_in_tx(
                &mut conn,
                state.meta.role(RoleKind::Owner),
                false,
                &[name.to_string()],
            )
            .await?;
            sqlx::query("delete from ruum_meta.roles where role_name = $1 and binding is not null")
                .persistent(false)
                .bind(name)
                .execute(&mut conn)
                .await
                .map_err(|e| internal("forget the app role in a restore point", e))?;
            run(&mut conn, "commit", "commit".to_string()).await
        }
        .await;
        let _ = conn.close().await;
        r
    }
    .await;
    let closed = set_allow_connections(engine, snapshot, false).await;
    result?;
    closed
}

/// The app roles of a copy's meta data go: a copy, a restore point and a fresh restore have none.
pub(crate) async fn forget_rows(conn: &mut PgConnection) -> Result<(), EngineError> {
    run(
        conn,
        "forget the source's app roles",
        "delete from ruum_meta.roles where binding is not null".to_string(),
    )
    .await
}

/// Records `rows` as the app roles of the database of `conn` (a restore in place keeps the
/// current app roles, not those of the restore point).
pub(crate) async fn write_rows(
    conn: &mut PgConnection,
    rows: &[AppRow],
) -> Result<(), EngineError> {
    forget_rows(conn).await?;
    for row in rows {
        insert_row(conn, row).await?;
    }
    Ok(())
}

/// Grants `CONNECT` on the database `name` to the app roles `rows` (a restore in place makes the
/// database again).
pub(crate) async fn grant_connect(
    engine: &PostgresEngine,
    name: &str,
    rows: &[AppRow],
) -> Result<(), EngineError> {
    if rows.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = rows.iter().map(|r| ident(&r.role_name)).collect();
    let mut admin = engine.admin().await?;
    run(
        &mut admin,
        "grant connect to the app roles",
        format!(
            "grant connect on database {} to {}",
            ident(name),
            names.join(", ")
        ),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pbkdf2_matches_the_test_vectors() {
        assert_eq!(
            hex::encode(pbkdf2_sha256(b"password", b"salt", 1)),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        assert_eq!(
            hex::encode(pbkdf2_sha256(b"password", b"salt", 4096)),
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
        );
    }

    #[test]
    fn hmac_matches_rfc_4231() {
        // RFC 4231 test case 2.
        assert_eq!(
            hex::encode(hmac_sha256(
                b"Jefe",
                &[b"what do ya want ", b"for nothing?"]
            )),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn the_comment_of_a_role_says_who_holds_its_password() {
        let tag = tenant_tag(Uuid::nil());
        let holder = holder_tag(Uuid::now_v7());
        assert_eq!(role_comment(&tag, false, None), tag);
        for second in [false, true] {
            let c = role_comment(&tag, second, Some((&holder, 42)));
            assert_eq!(hold_of(&c), Some((holder.clone(), 42)), "{c}");
            // The parts that the sums of the budget read.
            let base = c.split(HOLDER).next().unwrap();
            assert_eq!(base == tag, !second, "{c}");
            assert_eq!(base.ends_with(SECOND), second, "{c}");
        }
        assert_eq!(hold_of(&tag), None);
        // The mark of a dropped database and the rest do not take each other's place.
        let old = format!("{DROPPED_WITH}d_0011");
        assert_eq!(hold_of(&old), None);
        assert_eq!(mark_of(&old), ("", Some("d_0011")));
        let c = role_comment(&tag, true, Some((&holder, 42)));
        assert_eq!(mark_of(&c), (c.as_str(), None));
        assert_eq!(marked(&c, None), c);
        let both = marked(&c, Some("d_0011"));
        assert!(both.starts_with(&tag), "{both}");
        assert_eq!(mark_of(&both), (c.as_str(), Some("d_0011")));
        assert_eq!(hold_of(&both), Some((holder, 42)));
        let first = neutral_name("r_");
        let second = second_name(&first);
        assert!(second.len() == 18 && second.starts_with("r_"), "{second}");
        assert_ne!(second_name(&second), first);
    }

    #[test]
    fn passwords_are_long_random_hex_and_the_verifier_hides_them() {
        let a = new_password().unwrap();
        let b = new_password().unwrap();
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
        let v = scram_verifier(&a).unwrap();
        assert!(v.starts_with("SCRAM-SHA-256$4096:"), "{v}");
        assert!(!v.contains(&a));
    }
}
