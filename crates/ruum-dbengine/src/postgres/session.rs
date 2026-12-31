//! Untrusted statements: queries and the statements of a migration's `up`.
//!
//! Each runs in a pooled session that logged in as the role of the request, in its own
//! transaction (`BEGIN`, read-only when the request or the kind cannot write), with
//! `SET LOCAL statement_timeout` (decision 0004-14). Before anything runs, the splitter refuses
//! more than one statement in a query and transaction control in a query or an `up` (decision
//! 0004-34 d; the first line). After each untrusted statement the engine checks that the
//! transaction is still open (the second line): the transaction start time (`now()`) must be
//! the one recorded at `BEGIN`. A failed or ended transaction closes the connection; a clean one
//! goes back to the pool after `DISCARD ALL`.
//!
//! The driver reads each message of the server whole, and one row can have 1 GB, so the caps of a
//! request act too late for one large cell. While an untrusted statement runs, the connection
//! refuses a message over [`message_limit`] by its header (deep review 1, SQL-2): a read ends as
//! `truncated`, anything else fails with `54000`, and the connection is closed. A row can also take
//! much more memory than it has bytes on the wire (an array of `NULL`s), so its cells are charged
//! to [`cell_budget`] before they are decoded; the result ends there as `truncated`.

use super::errors::{self, internal};
use super::pool::Lease;
use super::values::{self, CellError, TypeFacts};
use super::{DbState, PostgresEngine, app_roles, catalog, setup, split};
use crate::error::EngineError;
use crate::model::*;
use crate::role::{RoleKind, RoleRef};
use futures::TryStreamExt;
use sqlx::postgres::PgTypeInfo;
use sqlx::{Column, Either, Executor, PgConnection, Row, SqlSafeStr, Statement};
use std::collections::HashMap;
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::time::Duration;

/// What the statement hook sees before an untrusted statement runs.
#[derive(Debug, Clone)]
pub struct UntrustedStatement {
    /// The database (`d_...`).
    pub database: String,
    /// The role of the request (`r_...`).
    pub role_name: String,
    pub kind: RoleKind,
    /// `session_user` of the session the statement runs in.
    pub session_user: String,
    /// `current_user` of that session.
    pub current_user: String,
    pub backend_pid: i32,
    pub sql: String,
}

/// Pins the session options that change how the server lexes a statement's text (T-97). The
/// statement rules and [`split`] lex with standard strings (sqlparser) and UTF-8; a
/// `set_config('standard_conforming_strings', 'off', true)` in a `DO` block, or a role default
/// left by `ALTER ROLE ... SET`, would make the server read a later string differently, so text
/// that the rules took as a comment would run. [`begin`] sets these for every request and
/// [`limit`] again before each statement of `up`.
const LEXING: &str =
    "set local standard_conforming_strings = on; set local client_encoding = 'UTF8'";

/// Opens the request's transaction: read-only or not, with the timeout and the [`LEXING`]
/// options. Returns the marker of the transaction (its start time in microseconds) and the
/// session's users. For a lens kind (`lens_schema`) it is [`EngineError::NotReady`] while the lens
/// is not built: the database itself says so ([`setup::drop_lens`]), whichever server dropped it.
pub(super) async fn begin(
    conn: &mut PgConnection,
    read_only: bool,
    timeout: Duration,
    lens_schema: Option<&str>,
) -> Result<(i64, String, String), EngineError> {
    let ms = timeout.as_millis().clamp(1, i32::MAX as u128);
    let mode = if read_only { " read only" } else { "" };
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "begin isolation level read committed{mode}; set local statement_timeout = {ms}; \
         set local lock_timeout = {ms}; {LEXING}"
    )))
    .execute(&mut *conn)
    .await
    .map_err(|e| internal("begin the request's transaction", e))?;
    let row = sqlx::query(
        "select (extract(epoch from pg_catalog.now()) * 1000000)::int8, \
                session_user::text, current_user::text, \
                $1::text is null or coalesce(pg_catalog.has_schema_privilege( \
                    pg_catalog.to_regnamespace($1::text), 'usage'), false)",
    )
    .persistent(false)
    .bind(lens_schema)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| internal("read the transaction marker", e))?;
    let lens_ready: bool = row.get(3);
    if !lens_ready {
        return Err(EngineError::NotReady);
    }
    Ok((row.get(0), row.get(1), row.get(2)))
}

/// Whether the request's transaction is still open (decision 0004-34 d): the start time of the
/// current transaction is the one recorded at `BEGIN`. After a `COMMIT` or `ROLLBACK` the check
/// runs in a transaction of its own, which started later.
async fn transaction_state(conn: &mut PgConnection, marker: i64) -> TransactionState {
    match sqlx::query("select (extract(epoch from pg_catalog.now()) * 1000000)::int8")
        .persistent(false)
        .fetch_one(&mut *conn)
        .await
    {
        Ok(row) if row.get::<i64, _>(0) == marker => TransactionState::Open,
        _ => TransactionState::Ended,
    }
}

fn call_hook(
    engine: &PostgresEngine,
    state: &DbState,
    lease: &Lease,
    kind: RoleKind,
    users: &(String, String),
    sql: &str,
) {
    if let Some(hook) = &engine.hook {
        hook(&UntrustedStatement {
            database: state.name.clone(),
            role_name: state.meta.role(kind).to_string(),
            kind,
            session_user: users.0.clone(),
            current_user: users.1.clone(),
            backend_pid: lease.backend_pid,
            sql: sql.to_string(),
        });
    }
}

/// The kinds whose lens hides a value and that may write: `masked_write` (agents without
/// `read_personal`) and `write` (people with `edit`, agents with `read_personal`; lens
/// `nosecret`). Tenant code may not run on the real rows of a live database in their writable
/// transactions (decision 0004-38).
pub(crate) fn masked_write_kind(kind: RoleKind) -> bool {
    matches!(kind, RoleKind::MaskedWrite | RoleKind::Write)
}

/// `statement_not_allowed` (`tenant_code_on_live`) when the database holds tenant code; checked
/// in the request's own transaction (decision 0004-38).
pub(super) async fn refuse_tenant_code(
    conn: &mut PgConnection,
    state: &DbState,
) -> Result<(), EngineError> {
    let found = super::depends::tenant_code(conn, state.meta.role(RoleKind::Owner)).await?;
    if found.any() {
        return Err(EngineError::StatementNotAllowed(
            "tenant_code_on_live".to_string(),
        ));
    }
    Ok(())
}

/// Refuses transaction control before anything runs (the first line).
fn refuse_transaction_control(engine: &PostgresEngine, stmt: &str) -> Result<(), EngineError> {
    #[cfg(test)]
    if engine.allow_transaction_control.load(Ordering::SeqCst) {
        return Ok(());
    }
    let _ = engine;
    if split::is_transaction_control(stmt) {
        return Err(EngineError::StatementNotAllowed(
            "transaction_control".to_string(),
        ));
    }
    Ok(())
}

/// Turns off the two plans that read a table in the order of an index, for the open transaction
/// ([`crate::DatabaseEngine::execute_without_index_order`]). A condition on an indexed column
/// still uses its index through a bitmap scan, which reads the rows in their order in the table.
/// The kinds that this serves cannot change a setting back (`set_config` is revoked, `SET` is
/// refused).
const NO_INDEX_ORDER: &str =
    "set local enable_indexscan = off; set local enable_indexonlyscan = off";

/// `execute`: one untrusted statement of the query API; `index_order` false adds
/// [`NO_INDEX_ORDER`].
pub(crate) async fn execute(
    engine: &PostgresEngine,
    role: &RoleRef,
    request: &StatementRequest,
    index_order: bool,
) -> Result<StatementOutcome, EngineError> {
    // The platform never runs a statement as an app kind (card D-5).
    role.require_platform()?;
    let state = engine.resolve(role.database()).await?;
    let kind = role.kind();
    let pieces = split::split(&request.sql);
    if pieces.len() > 1 {
        return Err(EngineError::MultipleStatements);
    }
    if let Some(stmt) = pieces.first() {
        refuse_transaction_control(engine, stmt)?;
        if !kind.can_change_schema() && split::is_schema_change(stmt) {
            return Err(EngineError::PermissionDenied("schema_change".to_string()));
        }
    }
    let row_write = pieces.first().is_some_and(|s| split::is_row_write(s));
    let _gate = engine.enter(&state).await?;
    let lens_schema = match kind {
        RoleKind::Read | RoleKind::Write => Some("ruum_nosecret"),
        RoleKind::MaskedRead | RoleKind::MaskedWrite => Some("ruum_masked"),
        _ => None,
    };
    let _lens = if lens_schema.is_some() {
        Some(
            tokio::time::timeout(engine.config.request_wait, state.lens.read())
                .await
                .map_err(|_| EngineError::NotReady)?,
        )
    } else {
        None
    };
    let pool = engine.pool(&state, kind);
    let mut lease = pool.acquire(engine).await?;
    let read_only = request.mode == StatementMode::Read || !kind.can_write();
    let (marker, session_user, current_user) =
        match begin(lease.conn(), read_only, request.timeout, lens_schema).await {
            Ok(v) => v,
            Err(e) => {
                lease.close().await;
                return Err(e);
            }
        };
    if !index_order && let Err(e) = sqlx::raw_sql(NO_INDEX_ORDER).execute(lease.conn()).await {
        lease.close().await;
        return Err(internal("turn off the index order", e));
    }
    call_hook(
        engine,
        &state,
        &lease,
        kind,
        &(session_user, current_user),
        &request.sql,
    );
    // The engine's line of decision 0004-38 (review-Q-2-2 P-1, review-Q-2-3 R-1 and N-2): a
    // masked session (`masked_write`, `write`: a lens that hides a value) never runs tenant code
    // on the real rows of a live database. It follows the session, not the query layer's view of
    // the statement: every writable transaction of such a kind is checked, before the statement
    // (a clear refusal) and again after it, before `COMMIT`. The second check closes the race of a
    // trigger made in between: DDL that commits before the statement's locks is seen, DDL after
    // them waits for this transaction, and the rollback takes back what the code wrote.
    // Draft branches do not exist yet: the card that builds them marks their engine copy, and
    // this line then lets tenant code run there (the rule allows it on masked data).
    let guarded = masked_write_kind(kind) && !read_only;
    if guarded && let Err(e) = refuse_tenant_code(lease.conn(), &state).await {
        lease.close().await;
        return Err(e);
    }
    #[cfg(test)]
    if guarded {
        let script = engine.between_checks.lock().take();
        if let Some(script) = script {
            let (mut owner, _) = engine.pool(&state, RoleKind::Owner).open(engine).await?;
            sqlx::raw_sql(sqlx::AssertSqlSafe(script))
                .execute(&mut owner)
                .await
                .map_err(|e| internal("run the script between the checks", e))?;
            let _ = sqlx::Connection::close(owner).await;
        }
    }
    let result = match run_statement(lease.conn(), request, read_only).await {
        Ok((outcome, true)) => Ok(outcome),
        Ok((outcome, false)) => {
            // A row over the message limit ended a read. The rest of the answer cannot be read;
            // closing the connection ends the statement and rolls back its read-only transaction.
            lease.close().await;
            return Ok(outcome);
        }
        Err(e) => Err(e),
    };
    let tx = transaction_state(lease.conn(), marker).await;
    let result = match result {
        Ok(outcome) if guarded && tx == TransactionState::Open => {
            refuse_tenant_code(lease.conn(), &state)
                .await
                .map(|()| outcome)
        }
        other => other,
    };
    match (result, tx) {
        (Ok(outcome), TransactionState::Open) => {
            let end = if read_only { "rollback" } else { "commit" };
            // A deferred trigger runs at `COMMIT`, and its error text can be large too.
            lease
                .conn()
                .set_max_message_len(Some(message_limit(request.max_bytes)));
            match sqlx::raw_sql(end).execute(lease.conn()).await {
                Ok(_) => {
                    lease.conn().set_max_message_len(None);
                    lease.release(engine).await;
                    Ok(outcome)
                }
                Err(e) => {
                    // A failure at COMMIT (a deferred constraint) fails like the statement.
                    lease.close().await;
                    Err(errors::at_end(e))
                }
            }
        }
        (Ok(_), TransactionState::Ended) => {
            lease.close().await;
            Err(EngineError::TransactionEnded)
        }
        (Err(e), _) => {
            // A migration on another server can drop the lens after `begin` looked. The names of
            // the views are then unknown to the statement, or their schema is closed.
            let lens_gone = match lens_schema {
                Some(schema) => !lens_built(lease.conn(), schema).await,
                None => false,
            };
            lease.close().await;
            if lens_gone {
                return Err(EngineError::NotReady);
            }
            // A write through a lens view by a kind that cannot write fails at the rewrite of
            // the view (no INSERT right), before the read-only check: it is a read-only refusal.
            match e {
                EngineError::PermissionDenied(m)
                    if read_only && (row_write || m.starts_with("permission denied for view")) =>
                {
                    Err(EngineError::ReadOnly)
                }
                other => Err(other),
            }
        }
    }
}

/// Whether the lens in `schema` is built, after a statement failed: in a new transaction, on the same
/// connection. True when the connection cannot say it any more (the statement's own error stays).
async fn lens_built(conn: &mut PgConnection, schema: &str) -> bool {
    let look = async {
        sqlx::raw_sql("rollback").execute(&mut *conn).await?;
        sqlx::query_scalar::<_, bool>(
            "select coalesce(pg_catalog.has_schema_privilege( \
                 pg_catalog.to_regnamespace($1::text), 'usage'), false)",
        )
        .persistent(false)
        .bind(schema)
        .fetch_one(&mut *conn)
        .await
    };
    match tokio::time::timeout(CANCEL_GRACE, look).await {
        Ok(Ok(built)) => built,
        Ok(Err(_)) | Err(_) => true,
    }
}

fn param_types(params: &[Value]) -> Vec<PgTypeInfo> {
    use sqlx::Type;
    use sqlx::postgres::types::Oid;
    params
        .iter()
        .map(|v| match v {
            Value::Null => PgTypeInfo::with_oid(Oid(0)),
            Value::Bool(_) => <bool as Type<sqlx::Postgres>>::type_info(),
            Value::Int(_) => <i64 as Type<sqlx::Postgres>>::type_info(),
            Value::Float(_) => <f64 as Type<sqlx::Postgres>>::type_info(),
            Value::Numeric(_) => PgTypeInfo::with_oid(Oid(values::oid::NUMERIC)),
            Value::Text(_) => <String as Type<sqlx::Postgres>>::type_info(),
            Value::Bytes(_) => <Vec<u8> as Type<sqlx::Postgres>>::type_info(),
            Value::Json(_) => {
                <sqlx::types::Json<serde_json::Value> as Type<sqlx::Postgres>>::type_info()
            }
            Value::Timestamp(_) => <time::OffsetDateTime as Type<sqlx::Postgres>>::type_info(),
            Value::Date(_) => <time::Date as Type<sqlx::Postgres>>::type_info(),
            Value::Uuid(_) => <uuid::Uuid as Type<sqlx::Postgres>>::type_info(),
            Value::Array(items) => match items.iter().find(|v| !matches!(v, Value::Null)) {
                Some(Value::Int(_)) => <Vec<i64> as Type<sqlx::Postgres>>::type_info(),
                Some(Value::Float(_)) => <Vec<f64> as Type<sqlx::Postgres>>::type_info(),
                Some(Value::Bool(_)) => <Vec<bool> as Type<sqlx::Postgres>>::type_info(),
                Some(Value::Uuid(_)) => <Vec<uuid::Uuid> as Type<sqlx::Postgres>>::type_info(),
                _ => <Vec<String> as Type<sqlx::Postgres>>::type_info(),
            },
        })
        .collect()
}

/// Reads the facts of the result types (their names, enums and arrays), as the role.
async fn type_facts(
    conn: &mut PgConnection,
    oids: &[u32],
) -> Result<HashMap<u32, TypeFacts>, EngineError> {
    let ids: Vec<i64> = oids.iter().map(|o| i64::from(*o)).collect();
    let rows = sqlx::query(
        "select t.oid::int8, pg_catalog.format_type(t.oid, null), \
                (t.typtype = 'e' or t.typcategory = 'S'), \
                case when t.typcategory = 'A' and t.typelem <> 0 then t.typelem::int8 end \
           from pg_catalog.pg_type t where t.oid = any($1::pg_catalog.oid[])",
    )
    .persistent(false)
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await
    .map_err(errors::untrusted)?;
    let mut out = HashMap::new();
    for r in rows {
        let oid: i64 = r.get(0);
        let elem: Option<i64> = r.get(3);
        out.insert(
            oid as u32,
            TypeFacts {
                name: r.get(1),
                text_like: r.get(2),
                element: elem.map(|e| e as u32),
            },
        );
    }
    Ok(out)
}

/// The table columns the result columns come from. A column of a lens view
/// (`ruum_nosecret.t`, `ruum_masked.t`) comes from the same column of `public.t`.
async fn sources(
    conn: &mut PgConnection,
    origins: &[(u32, i16)],
) -> Result<HashMap<(u32, i16), ColumnRef>, EngineError> {
    if origins.is_empty() {
        return Ok(HashMap::new());
    }
    let rels: Vec<i64> = origins.iter().map(|(r, _)| i64::from(*r)).collect();
    let nums: Vec<i16> = origins.iter().map(|(_, a)| *a).collect();
    let rows = sqlx::query(
        "select o.rel::int8, o.num, n.nspname::text, c.relname::text, a.attname::text
           from rows from (pg_catalog.unnest($1::int8[]), pg_catalog.unnest($2::int2[])) o(rel, num)
           join pg_catalog.pg_attribute a on a.attrelid = o.rel::pg_catalog.oid and a.attnum = o.num
           join pg_catalog.pg_class c on c.oid = a.attrelid
           join pg_catalog.pg_namespace n on n.oid = c.relnamespace",
    )
    .persistent(false)
    .bind(&rels)
    .bind(&nums)
    .fetch_all(&mut *conn)
    .await
    .map_err(errors::untrusted)?;
    let mut out = HashMap::new();
    for r in rows {
        let rel: i64 = r.get(0);
        let num: i16 = r.get(1);
        let mut schema: String = r.get(2);
        if schema == "ruum_nosecret" || schema == "ruum_masked" {
            schema = "public".to_string();
        } else if schema.starts_with("ruum_") {
            continue;
        }
        out.insert(
            (rel as u32, num),
            ColumnRef {
                schema,
                table: r.get(3),
                column: r.get(4),
            },
        );
    }
    Ok(out)
}

/// A result column: its name, its type OID and the table column it comes from.
type ColumnInfo = (String, u32, Option<(u32, i16)>);

/// What a message may have on top of the byte cap of the request: the lengths and the framing of
/// its cells, and types whose text is longer on the wire than in the result.
const MESSAGE_MARGIN: u64 = 1024 * 1024;
/// The message limit of a statement without a byte cap (a statement of `up`, whose rows nobody
/// reads).
const MESSAGE_LIMIT_WITHOUT_CAP: u64 = 64 * 1024 * 1024;

/// The longest message of the server that an untrusted statement may send (see the module docs).
pub(crate) fn message_limit(max_bytes: Option<u64>) -> usize {
    let limit = max_bytes.map_or(MESSAGE_LIMIT_WITHOUT_CAP, |cap| {
        cap.saturating_add(MESSAGE_MARGIN)
    });
    usize::try_from(limit).unwrap_or(usize::MAX)
}

/// The memory that the decoded cells of a statement may take, per byte of its byte cap, and at
/// least (provisional, not measured: a small number takes 8 bytes of the cap and 64 in memory).
const CELL_MEMORY_PER_BYTE: u64 = 16;
const CELL_MEMORY_LEAST: u64 = 8 * 1024 * 1024;

/// What the decoded cells of an untrusted statement may take in memory (see the module docs).
pub(crate) fn cell_budget(max_bytes: Option<u64>) -> values::Budget {
    let cap = max_bytes.unwrap_or(MESSAGE_LIMIT_WITHOUT_CAP);
    values::Budget::new(
        cap.saturating_mul(CELL_MEMORY_PER_BYTE)
            .max(CELL_MEMORY_LEAST),
    )
}

/// Runs the statement inside the open transaction with the message limit, and reads its result
/// with the caps. The flag is false when a row over the message limit ended a read: the
/// connection cannot be used any more.
async fn run_statement(
    conn: &mut PgConnection,
    request: &StatementRequest,
    read_only: bool,
) -> Result<(StatementOutcome, bool), EngineError> {
    conn.set_max_message_len(Some(message_limit(request.max_bytes)));
    let out = run_limited(conn, request, read_only).await;
    if matches!(out, Ok((_, true))) {
        conn.set_max_message_len(None);
    }
    // After a failure the limit stays: a part of a large message can still wait in the socket, and
    // the caller asks for the state of the transaction before it closes the connection.
    out
}

async fn run_limited(
    conn: &mut PgConnection,
    request: &StatementRequest,
    read_only: bool,
) -> Result<(StatementOutcome, bool), EngineError> {
    let types = param_types(&request.params);
    let statement = (&mut *conn)
        .prepare_with(
            sqlx::AssertSqlSafe(request.sql.clone()).into_sql_str(),
            &types,
        )
        .await
        .map_err(errors::untrusted)?;
    let columns: Vec<ColumnInfo> = statement
        .columns()
        .iter()
        .map(|c| {
            let oid = c.type_info().oid().map(|o| o.0).unwrap_or(0);
            let origin = match (c.relation_id(), c.relation_attribute_no()) {
                (Some(rel), Some(num)) if rel.0 != 0 && num > 0 => Some((rel.0, num)),
                _ => None,
            };
            (c.name().to_string(), oid, origin)
        })
        .collect();
    let mut oids: Vec<u32> = columns.iter().map(|c| c.1).collect();
    oids.sort_unstable();
    oids.dedup();
    let mut facts = type_facts(conn, &oids).await?;
    // Element types of arrays, for their names and kinds.
    let elems: Vec<u32> = facts
        .values()
        .filter_map(|f| f.element)
        .filter(|e| !facts.contains_key(e))
        .collect();
    if !elems.is_empty() {
        facts.extend(type_facts(conn, &elems).await?);
    }
    let origins: Vec<(u32, i16)> = columns.iter().filter_map(|c| c.2).collect();
    let sources = sources(conn, &origins).await?;

    let args = values::arguments(&request.params)?;
    let mut rows_out: Vec<Vec<Value>> = Vec::new();
    let mut bytes_out: u64 = 0;
    let mut budget = cell_budget(request.max_bytes);
    let mut truncated = false;
    let mut rows_affected: u64 = 0;
    let mut readable = true;
    let lookup = |oid: u32| facts.get(&oid).cloned();
    {
        // One statement only (the server refuses more in a prepared statement); `fetch_many`
        // gives the command tag, so `rows_affected` of a capped write still counts every row.
        #[allow(deprecated)]
        let mut stream = sqlx::query_with(sqlx::AssertSqlSafe(request.sql.clone()), args)
            .persistent(false)
            .fetch_many(&mut *conn);
        loop {
            let item = match stream.try_next().await {
                Ok(Some(item)) => item,
                Ok(None) => break,
                // A write fails instead: its changes need the end of its transaction.
                Err(e) if read_only && errors::is_large_row(&e) => {
                    truncated = true;
                    readable = false;
                    break;
                }
                Err(e) => return Err(errors::untrusted(e)),
            };
            match item {
                Either::Left(done) => rows_affected += done.rows_affected(),
                Either::Right(row) => {
                    if truncated || rows_out.len() as u64 >= request.max_rows {
                        truncated = true;
                        continue;
                    }
                    let mut cells = Vec::with_capacity(columns.len());
                    for (i, (_, oid, _)) in columns.iter().enumerate() {
                        let raw = row.try_get_raw(i).map_err(errors::untrusted)?;
                        match values::cell(raw, *oid, &lookup, &mut budget) {
                            Ok(v) => cells.push(v),
                            Err(CellError::OverBudget) => {
                                truncated = true;
                                break;
                            }
                            Err(CellError::Engine(e)) => return Err(e),
                        }
                    }
                    if truncated {
                        continue;
                    }
                    let size: u64 = cells.iter().map(Value::size_bytes).sum();
                    if request
                        .max_bytes
                        .is_some_and(|cap| bytes_out.saturating_add(size) > cap)
                    {
                        truncated = true;
                        continue;
                    }
                    bytes_out += size;
                    rows_out.push(cells);
                }
            }
        }
    }
    let columns = columns
        .into_iter()
        .map(|(name, oid, origin)| ResultColumn {
            name,
            type_name: facts
                .get(&oid)
                .map(|f| f.name.clone())
                .unwrap_or_else(|| oid.to_string()),
            source: origin.and_then(|o| sources.get(&o).cloned()),
        })
        .collect();
    let outcome = StatementOutcome {
        columns,
        rows: rows_out,
        truncated,
        rows_affected: (!read_only).then_some(rows_affected),
    };
    Ok((outcome, readable))
}

/// `apply_migration` (decision 0004-34 f): drop the lens views; run `up` in an `owner`
/// session in one transaction; then read the catalog, sync it and rebuild the lens views in
/// one `ruum_dbhost` transaction, also after a failed `up`. The lens kinds wait (then get
/// `database_not_ready`) while the views are gone.
pub(crate) async fn apply_migration(
    engine: &PostgresEngine,
    db: &DatabaseRef,
    request: &MigrationRequest,
    sync: &dyn CatalogSync,
) -> Result<MigrationOutcome, EngineError> {
    let state = engine.resolve(db).await?;
    let _gate = engine.enter(&state).await?;
    let _ops = state.ops.lock().await;
    let _lens = state.lens.write().await;
    // Before anything changes: a list that cannot be read runs nothing.
    let apps = app_roles::names(engine, &state.name).await?;
    setup::drop_lens_now(engine, &state).await?;
    let up = run_up(engine, &state, request, &apps).await;
    let synced = setup::sync_and_rebuild(engine, &state, sync, true).await;
    // Without the rebuild the lens stays dropped, and its schemas closed ([`setup::drop_lens`]).
    match (up, synced) {
        (Err(e), _) => Err(EngineError::MigrationFailed(Box::new(e))),
        // `up` is committed, so every failure of the rebuild has this one kind: the caller keeps
        // its mark and the database stays `updating`. Another kind (`NotReady`) says that nothing
        // changed.
        (Ok(_), Err(e @ EngineError::CatalogSync(_))) => Err(e),
        (Ok(_), Err(e)) => Err(EngineError::CatalogSync(e.to_string())),
        (Ok((catalog, closed_to_public)), Ok(_)) => Ok(MigrationOutcome {
            catalog,
            closed_to_public,
        }),
    }
}

/// The wall-clock limit of a whole migration, in statement timeouts (decision 0004-35): a
/// migration of many statements, each under its own timeout, still ends.
pub(crate) const MIGRATION_WALL_CLOCK_TIMEOUTS: u32 = 10;

/// How long past a limit the engine waits for the server's own cancel (its
/// `statement_timeout`) before it sends a cancel of its own and closes the connection.
const CANCEL_GRACE: Duration = Duration::from_secs(2);

/// Sets the request's `statement_timeout` and `lock_timeout` again (decision 0004-35), before
/// each statement of `up`: a `SET LOCAL` or a `set_config` in a `DO` block of one statement
/// does not lift the limits of the next. The server arms a statement's timer when the statement
/// starts, so a statement cannot lift its own. It pins the [`LEXING`] options again too: the
/// server lexes each statement after this runs.
async fn limit(conn: &mut PgConnection, timeout: Duration) -> Result<(), EngineError> {
    let ms = timeout.as_millis().clamp(1, i32::MAX as u128);
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "set local statement_timeout = {ms}; set local lock_timeout = {ms}; {LEXING}"
    )))
    .execute(&mut *conn)
    .await
    .map(|_| ())
    .map_err(|e| internal("set the limits of a migration statement", e))
}

/// Cancels the running statement of the backend `pid`, from another session of the same role
/// (the owner may signal its own role's sessions; the copy's drain does the same). Best effort:
/// the caller closes the connection afterwards.
async fn cancel_backend(engine: &PostgresEngine, state: &DbState, kind: RoleKind, pid: i32) {
    let pool = engine.pool(state, kind);
    let Ok((mut conn, _)) = pool.open(engine).await else {
        return;
    };
    let _ = sqlx::query("select pg_catalog.pg_cancel_backend($1)")
        .persistent(false)
        .bind(pid)
        .execute(&mut conn)
        .await;
    let _ = sqlx::Connection::close(conn).await;
}

/// Runs the deferred triggers of a migration before [`close_to_public`] looks, and resolves the
/// names of that step in `pg_catalog` only.
const BEFORE_CLOSE: &str = "set constraints all immediate; \
     set local search_path = pg_catalog, pg_temp";

/// The last step of a migration (backlog D2-7), as `owner` in its transaction: takes away what
/// `PUBLIC` may do with the relations of the schema `public`, and its `EXECUTE` on the routines
/// there that run with the rights of the owner (`SECURITY DEFINER`; Postgres gives `PUBLIC` that
/// right on each new routine). The statement rules refuse a plain `GRANT ... TO PUBLIC`, but they
/// do not see into a `DO` block or a function. Returns what it took away, for the author.
///
/// Who calls such a routine today goes on by name: the app roles of the database (`apps`) and the
/// kinds of [`app_roles::ROUTINE_KINDS`]. `ruum_dbhost` gets the right as the mark that a later app
/// role, and the roles of a copy, get it too ([`app_roles::routine_grants_sql`]). The kinds that only
/// read through a lens get nothing: no lens reaches a routine of the tenant. A routine from which
/// the author took the right of `PUBLIC` has no mark, so nobody gets anything on it. The app roles
/// need nothing on a relation: they have their own rights there.
async fn close_to_public(
    conn: &mut PgConnection,
    state: &DbState,
    apps: &[String],
) -> Result<Vec<String>, EngineError> {
    sqlx::raw_sql(BEFORE_CLOSE)
        .execute(&mut *conn)
        .await
        .map_err(errors::at_end)?;
    let kinds = app_roles::ROUTINE_KINDS.map(|k| state.meta.role(k).to_string());
    let callers: Vec<String> = apps.iter().chain(&kinds).cloned().collect();
    let rows = sqlx::query(
        "with me as (select oid from pg_roles where rolname = current_user),
              objects as (
                select format('%s %s', case c.relkind when 'S' then 'sequence' when 'v' then 'view'
                                         when 'm' then 'materialized view' else 'table' end,
                              c.oid::regclass) as what,
                       format('%s %s', case c.relkind when 'S' then 'sequence' else 'table' end,
                              c.oid::regclass) as target,
                       a.grantor, a.grantee, a.is_grantable, false as routine
                  from pg_class c,
                       lateral (select * from aclexplode(c.relacl)
                                union all
                                select x.* from pg_attribute t, aclexplode(t.attacl) x
                                 where t.attrelid = c.oid) a
                 where c.relnamespace = 'public'::regnamespace and c.relowner = (select oid from me)
                   and c.relkind in ('r', 'p', 'v', 'm', 'f', 'S')
                union all
                select format('routine %s', p.oid::regprocedure),
                       format('routine %s', p.oid::regprocedure),
                       a.grantor, a.grantee, a.is_grantable, true
                  from pg_proc p,
                       aclexplode(coalesce(p.proacl, acldefault('f', p.proowner))) a
                 where p.pronamespace = 'public'::regnamespace and p.proowner = (select oid from me)
                   and p.prosecdef)
         select what,
                -- A right that another role passed on: its grant option goes, and with CASCADE all
                -- that came of it. The role keeps the right itself.
                coalesce(string_agg(distinct format(
                    'revoke grant option for all privileges on %s from %I cascade; ', target, r.rolname),
                    '') filter (where is_grantable and grantee <> (select oid from me)), '')
                || case when routine then format('grant execute on %s to ruum_dbhost; ', target) else '' end
                || format('revoke all privileges on %s from public', target) as sql
           from objects left join pg_roles r on r.oid = grantee
          group by what, target, routine
         having bool_or(grantee = 0)",
    )
    .persistent(false)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| internal("list the rights of PUBLIC", e))?;
    let mut closed = Vec::with_capacity(rows.len());
    for row in rows {
        sqlx::raw_sql(sqlx::AssertSqlSafe(row.get::<String, _>("sql")))
            .execute(&mut *conn)
            .await
            .map_err(errors::untrusted)?;
        closed.push(row.get("what"));
    }
    // Every marked routine, not only those of this migration: `up` may have taken the right from one
    // of these roles.
    let grants = app_roles::routine_grants_sql(&callers);
    sqlx::raw_sql(sqlx::AssertSqlSafe(grants))
        .execute(&mut *conn)
        .await
        .map_err(errors::untrusted)?;
    closed.sort();
    Ok(closed)
}

/// [`close_to_public`] again in a transaction of its own, for what the commit of the migration itself
/// may have given. In this transaction no code of the tenant runs, and each try has a new session:
/// `up` may have left settings in its own, and [`pool::RolePool::open`] resets the ones of the role.
/// Tried [`CLOSE_AGAIN_TRIES`] times. The migration is committed, so a failure must not say that it
/// failed: it is logged, and the next migration closes the schema (operator's notes, DBCL-1).
async fn close_after_commit(
    engine: &PostgresEngine,
    state: &DbState,
    apps: &[String],
) -> Result<Vec<String>, EngineError> {
    let mut tries = 0;
    loop {
        tries += 1;
        match close_once_more(engine, state, apps).await {
            Err(e) if tries < CLOSE_AGAIN_TRIES => {
                tracing::warn!(database = %state.name, error = %e, "closing the schema is tried again");
            }
            done => return done,
        }
    }
}

/// Whether the error of a `COMMIT` says for sure that nothing was committed: an answer of the server
/// that does not come from the end of the session (class 57) or of the connection (class 08). The
/// schema is then the one from before the migration, and nothing is taken from it.
fn rolled_back(e: &sqlx::Error) -> bool {
    errors::sqlstate(e).is_some_and(|code| !code.starts_with("57") && !code.starts_with("08"))
}

/// [`close_after_commit`], and a failure goes to the log.
async fn close_late(engine: &PostgresEngine, state: &DbState, apps: &[String]) -> Vec<String> {
    close_after_commit(engine, state, apps)
        .await
        .unwrap_or_else(|e| {
            tracing::error!(database = %state.name, error = %e,
                "the rights of PUBLIC were not looked at again after a migration");
            Vec::new()
        })
}

/// One try of [`close_after_commit`].
async fn close_once_more(
    engine: &PostgresEngine,
    state: &DbState,
    apps: &[String],
) -> Result<Vec<String>, EngineError> {
    #[cfg(test)]
    if engine.fail_close_again.load(Ordering::SeqCst) {
        return Err(EngineError::Internal("failed by the test".to_string()));
    }
    let pool = engine.pool(state, RoleKind::Owner);
    let (mut conn, _) = pool.open(engine).await?;
    let late = async {
        sqlx::raw_sql("begin read write")
            .execute(&mut conn)
            .await
            .map_err(|e| internal("begin to close the schema", e))?;
        limit(&mut conn, CLOSE_AGAIN_TIMEOUT).await?;
        let late = close_to_public(&mut conn, state, apps).await?;
        sqlx::raw_sql("commit")
            .execute(&mut conn)
            .await
            .map_err(|e| internal("commit the closed schema", e))?;
        Ok(late)
    }
    .await;
    let _ = sqlx::Connection::close(conn).await;
    late
}

/// How often [`close_after_commit`] tries.
const CLOSE_AGAIN_TRIES: u32 = 3;

/// The time limit of each statement of [`close_after_commit`].
const CLOSE_AGAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// Runs `up` as `owner` in one transaction; returns the catalog it left (read inside the
/// transaction) and what [`close_to_public`] took away. Rolls back on any failure and for a dry run.
///
/// Limits (decision 0004-35): each statement runs with `statement_timeout` and `lock_timeout`
/// set again to the request's timeout or to what is left of the migration's wall clock
/// ([`MIGRATION_WALL_CLOCK_TIMEOUTS`] timeouts), whichever is less. A statement that runs past
/// that by [`CANCEL_GRACE`] (the server did not cancel it) is cancelled by the engine with a
/// cancel request, and the connection is closed: `Timeout`.
async fn run_up(
    engine: &PostgresEngine,
    state: &DbState,
    request: &MigrationRequest,
    apps: &[String],
) -> Result<(Catalog, Vec<String>), EngineError> {
    let statements = split::split(&request.up);
    for stmt in &statements {
        refuse_transaction_control(engine, stmt)?;
    }
    let pool = engine.pool(state, RoleKind::Owner);
    let mut lease = pool.acquire(engine).await?;
    let deadline = tokio::time::Instant::now()
        + request
            .timeout
            .saturating_mul(MIGRATION_WALL_CLOCK_TIMEOUTS);
    let (marker, session_user, current_user) =
        match begin(lease.conn(), false, request.timeout, None).await {
            Ok(v) => v,
            Err(e) => {
                lease.close().await;
                return Err(e);
            }
        };
    let users = (session_user, current_user);
    lease.conn().set_max_message_len(Some(message_limit(None)));
    let mut failure = None;
    for stmt in &statements {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            failure = Some(EngineError::Timeout);
            break;
        }
        if let Err(e) = limit(lease.conn(), request.timeout.min(left)).await {
            failure = Some(e);
            break;
        }
        call_hook(engine, state, &lease, RoleKind::Owner, &users, stmt);
        let ran = tokio::time::timeout(
            request.timeout.min(left) + CANCEL_GRACE,
            sqlx::query(sqlx::AssertSqlSafe(stmt.to_string()))
                .persistent(false)
                .execute(lease.conn()),
        )
        .await;
        match ran {
            Err(_) => {
                cancel_backend(engine, state, RoleKind::Owner, lease.backend_pid).await;
                failure = Some(EngineError::Timeout);
                break;
            }
            Ok(Err(e)) => {
                failure = Some(errors::untrusted(e));
                break;
            }
            Ok(Ok(_)) => {}
        }
        if transaction_state(lease.conn(), marker).await == TransactionState::Ended {
            failure = Some(EngineError::TransactionEnded);
            break;
        }
    }
    if failure.is_none() {
        // The catalog read and the `COMMIT` (deferred constraints run there) get what is left.
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            failure = Some(EngineError::Timeout);
        } else if let Err(e) = limit(lease.conn(), request.timeout.min(left)).await {
            failure = Some(e);
        }
    }
    if let Some(e) = failure {
        lease.close().await;
        return Err(e);
    }
    lease.conn().set_max_message_len(None);
    let catalog = match catalog::read(lease.conn()).await {
        Ok(c) => c,
        Err(e) => {
            lease.close().await;
            return Err(e);
        }
    };
    // Deferred triggers of the migration run in `close_to_public`, else at `COMMIT`.
    lease.conn().set_max_message_len(Some(message_limit(None)));
    let mut closed = if request.dry_run {
        Vec::new()
    } else {
        match close_to_public(lease.conn(), state, apps).await {
            Ok(closed) => closed,
            Err(e) => {
                lease.close().await;
                return Err(e);
            }
        }
    };
    let end = if request.dry_run {
        "rollback"
    } else {
        "commit"
    };
    let ended = sqlx::raw_sql(end).execute(lease.conn()).await;
    #[cfg(test)]
    let ended = match engine.lose_commit_answer.load(Ordering::SeqCst) {
        true => ended.and(Err(sqlx::Error::PoolClosed)),
        false => ended,
    };
    match ended {
        Ok(_) => {
            lease.conn().set_max_message_len(None);
            lease.release(engine).await;
            if !request.dry_run {
                closed.extend(close_late(engine, state, apps).await);
                closed.sort();
                closed.dedup();
            }
            Ok((catalog, closed))
        }
        Err(e) => {
            lease.close().await;
            if !request.dry_run && !rolled_back(&e) {
                // The migration may be committed, with a right of PUBLIC that a trigger gave.
                close_late(engine, state, apps).await;
            }
            Err(errors::at_end(e))
        }
    }
}
