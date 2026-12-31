//! Exports with `pg_dump` and the import of an export into a new database (decision 0004-29).
//!
//! `pg_dump` runs as the database's `owner` kind (it owns the tables; `ruum_dbhost` cannot
//! read them), with `--exclude-schema=ruum_*`, `--no-owner` and `--no-privileges`: no Ruum
//! schema (so no key), no role, no grant. The binary is `RUUM_PG_DUMP` (default `pg_dump`); it
//! must be a PostgreSQL 17 client, because `pg_dump` refuses a newer server.
//!
//! [`PostgresEngine::import_sql`] loads such an export into a new database that the engine
//! makes with the key handed in, in one `owner` transaction, with the same rules as a
//! migration's `up` (no transaction control; each statement on its own). It skips what the new
//! database has already or what a session may not set: `psql` meta-commands (`\restrict`),
//! session settings (`SET`, `set_config`), `CREATE SCHEMA extensions` and the extensions (made
//! from the manifest). `COPY ... FROM stdin` blocks are loaded with the copy protocol.

use super::errors::{self, internal};
use super::pool::RolePool;
use super::{PostgresConfig, PostgresEngine, catalog, setup, split};
use crate::DatabaseEngine;
use crate::error::EngineError;
use crate::key::PseudonymKey;
use crate::model::*;
use crate::role::RoleKind;
use bytes::Bytes;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use url::Url;

/// Maximum stderr bytes kept from `pg_dump` for error reporting (the rest is drained so the
/// pipe never fills).
const MAX_STDERR_BYTES: usize = 8 * 1024;
/// Bounded in-flight chunks between the export pump task and the stream reader.
const EXPORT_CHANNEL_CHUNKS: usize = 2;
/// Default time limit without progress before an export stops and releases the drain gate.
pub(crate) const DEFAULT_EXPORT_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// `export`: a plain `pg_dump` of the database, streamed.
///
/// Holds the database's drain gate until `pg_dump` exits or the stream is dropped, reads `stderr`
/// concurrently with a bound, renews a changed role password once, and stops after
/// `export_idle_timeout` without progress.
pub(crate) async fn export(
    engine: &PostgresEngine,
    db: &DatabaseRef,
    format: ExportFormat,
) -> Result<Export, EngineError> {
    let state = engine.resolve(db).await?;
    if format != ExportFormat::Sql {
        return Err(EngineError::Unsupported(
            "a Postgres database exports as SQL (pg_dump) only".to_string(),
        ));
    }
    let gate = engine.enter_owned(&state).await?;
    let pool = engine.pool(&state, RoleKind::Owner);
    let password = pool.password(engine, false).await?;
    let first = spawn_pg_dump(&engine.config, &pool.role_name, &state.name, &password)?;
    let (tx, rx) = mpsc::channel::<Result<Bytes, EngineError>>(EXPORT_CHANNEL_CHUNKS);
    let tail_error: Arc<crate::lock::Mutex<Option<EngineError>>> = Default::default();
    let config = engine.config.clone();
    let admin = engine.admin.clone();
    let db_name = state.name.clone();
    let tail_task = tail_error.clone();
    tokio::spawn(async move {
        run_export(gate, pool, config, admin, db_name, first, tx, tail_task).await;
    });
    struct StreamState {
        rx: mpsc::Receiver<Result<Bytes, EngineError>>,
        tail_error: Arc<crate::lock::Mutex<Option<EngineError>>>,
        done: bool,
    }
    let body = futures::stream::unfold(
        StreamState {
            rx,
            tail_error,
            done: false,
        },
        |mut st| async move {
            if st.done {
                return None;
            }
            match st.rx.recv().await {
                Some(item) => {
                    if item.is_err() {
                        st.done = true;
                    }
                    Some((item, st))
                }
                None => {
                    st.done = true;
                    let err = st.tail_error.lock().take();
                    err.map(|err| (Err(err), st))
                }
            }
        },
    );
    Ok(Export {
        format,
        content_type: "application/sql",
        body: Box::pin(body),
    })
}

struct SpawnedDump {
    child: tokio::process::Child,
    stdout: tokio::process::ChildStdout,
    stderr_task: tokio::task::JoinHandle<String>,
}

fn spawn_pg_dump(
    config: &PostgresConfig,
    role_name: &str,
    db_name: &str,
    password: &str,
) -> Result<SpawnedDump, EngineError> {
    let options = config.connect_options();
    let mut command = tokio::process::Command::new(&config.pg_dump);
    for (name, value) in tls_env(&config.dbhost_url) {
        command.env(name, value);
    }
    let mut child = command
        .arg("--format=plain")
        .arg("--no-owner")
        .arg("--no-privileges")
        .arg("--no-comments")
        .arg("--exclude-schema=ruum_*")
        .arg("--host")
        .arg(options.get_host())
        .arg("--port")
        .arg(options.get_port().to_string())
        .arg("--username")
        .arg(role_name)
        .arg("--dbname")
        .arg(db_name)
        .env("PGPASSWORD", password)
        .env("PGCONNECT_TIMEOUT", "10")
        .env("PGAPPNAME", "ruum-dbengine-export")
        .env("LC_MESSAGES", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            EngineError::Internal(format!("cannot run {} (RUUM_PG_DUMP): {e}", config.pg_dump))
        })?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let stderr_task = tokio::spawn(read_stderr_bounded(stderr));
    Ok(SpawnedDump {
        child,
        stdout,
        stderr_task,
    })
}

/// Reads `pg_dump`'s stderr concurrently with stdout: keeps at most [`MAX_STDERR_BYTES`] and
/// drains the rest so the pipe never stalls the child process.
async fn read_stderr_bounded(mut stderr: tokio::process::ChildStderr) -> String {
    let mut kept = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stderr.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if kept.len() < MAX_STDERR_BYTES {
                    let take = n.min(MAX_STDERR_BYTES - kept.len());
                    kept.extend_from_slice(&buf[..take]);
                }
            }
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

/// True when `pg_dump` failed authentication (`28P01` / password authentication failed).
fn is_password_auth_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("password authentication failed") || lower.contains("28p01")
}

async fn stop_child(
    child: &mut tokio::process::Child,
    stderr_task: tokio::task::JoinHandle<String>,
) {
    let _ = child.kill().await;
    let _ = child.wait().await;
    stderr_task.abort();
}

#[allow(clippy::too_many_arguments)]
async fn run_export(
    gate: tokio::sync::OwnedRwLockReadGuard<()>,
    pool: Arc<RolePool>,
    config: PostgresConfig,
    admin: sqlx::PgPool,
    db_name: String,
    first: SpawnedDump,
    tx: mpsc::Sender<Result<Bytes, EngineError>>,
    tail_error: Arc<crate::lock::Mutex<Option<EngineError>>>,
) {
    let mut gate = Some(gate);
    let idle = config.export_idle_timeout;
    let mut current = Some(first);
    for attempt in 0..2 {
        let SpawnedDump {
            mut child,
            mut stdout,
            mut stderr_task,
        } = match current.take() {
            Some(spawned) => spawned,
            None => {
                let password = tokio::select! {
                    biased;
                    _ = tx.closed() => return,
                    res = pool.password_with(&config, &admin, true) => match res {
                        Ok(p) => p,
                        Err(e) => {
                            *tail_error.lock() = Some(e);
                            return;
                        }
                    },
                };
                match spawn_pg_dump(&config, &pool.role_name, &db_name, &password) {
                    Ok(spawned) => spawned,
                    Err(e) => {
                        *tail_error.lock() = Some(e);
                        return;
                    }
                }
            }
        };
        let mut sent_any = false;
        loop {
            let mut buf = vec![0u8; 64 * 1024];
            let read = tokio::select! {
                biased;
                _ = tx.closed() => {
                    stop_child(&mut child, stderr_task).await;
                    return;
                }
                res = tokio::time::timeout(idle, stdout.read(&mut buf)) => res,
            };
            match read {
                Err(_) => {
                    stop_child(&mut child, stderr_task).await;
                    *tail_error.lock() = Some(EngineError::Timeout);
                    return;
                }
                Ok(Err(e)) => {
                    stop_child(&mut child, stderr_task).await;
                    *tail_error.lock() = Some(EngineError::Internal(e.to_string()));
                    return;
                }
                Ok(Ok(0)) => {
                    let wait_res = tokio::select! {
                        biased;
                        _ = tx.closed() => {
                            stop_child(&mut child, stderr_task).await;
                            return;
                        }
                        res = tokio::time::timeout(idle, child.wait()) => res,
                    };
                    let status = match wait_res {
                        Err(_) => {
                            stop_child(&mut child, stderr_task).await;
                            *tail_error.lock() = Some(EngineError::Timeout);
                            return;
                        }
                        Ok(Err(e)) => {
                            stderr_task.abort();
                            *tail_error.lock() = Some(EngineError::Internal(e.to_string()));
                            return;
                        }
                        Ok(Ok(status)) => status,
                    };
                    let err = match tokio::time::timeout(idle, &mut stderr_task).await {
                        Ok(Ok(s)) => s,
                        Ok(Err(_)) => String::new(),
                        Err(_) => {
                            stderr_task.abort();
                            String::new()
                        }
                    };
                    if status.success() {
                        return;
                    }
                    if attempt == 0 && !sent_any && is_password_auth_error(&err) {
                        // Once more, with a new password.
                        break;
                    }
                    let msg = format!(
                        "pg_dump failed ({status}): {}",
                        err.lines().next().unwrap_or("")
                    );
                    *tail_error.lock() = Some(EngineError::Internal(msg));
                    return;
                }
                Ok(Ok(n)) => {
                    buf.truncate(n);
                    sent_any = true;
                    let send = tokio::time::timeout(idle, tx.send(Ok(Bytes::from(buf))));
                    tokio::pin!(send);
                    let send = loop {
                        tokio::select! {
                            biased;
                            res = &mut send => break res,
                            // Ended with its last output still unread (or a drain ended its
                            // session): no session is left that the gate is for.
                            _ = child.wait(), if gate.is_some() => gate = None,
                        }
                    };
                    match send {
                        Ok(Ok(())) => {}
                        Ok(Err(_)) => {
                            stop_child(&mut child, stderr_task).await;
                            return;
                        }
                        Err(_) => {
                            stop_child(&mut child, stderr_task).await;
                            *tail_error.lock() = Some(EngineError::Timeout);
                            return;
                        }
                    }
                }
            }
        }
    }
}

/// The TLS settings of the platform's connection for libpq: `pg_dump` gets no URL (the arguments of
/// a process are not secret), and without them it would take any certificate (card DS-4).
/// The names of the parameters are those that sqlx reads.
fn tls_env(dbhost_url: &str) -> Vec<(&'static str, String)> {
    let Ok(url) = Url::parse(dbhost_url) else {
        return Vec::new(); // The engine did not start with such a URL.
    };
    let name = |key: &str| match key {
        "sslmode" | "ssl-mode" => Some("PGSSLMODE"),
        "sslrootcert" | "ssl-root-cert" | "ssl-ca" => Some("PGSSLROOTCERT"),
        "sslcert" | "ssl-cert" => Some("PGSSLCERT"),
        "sslkey" | "ssl-key" => Some("PGSSLKEY"),
        _ => None,
    };
    let pairs = url.query_pairs();
    pairs
        .filter_map(|(k, v)| name(&k).map(|n| (n, v.into_owned())))
        .collect()
}

/// A statement of a dump that the import skips.
fn skipped(stmt: &str) -> bool {
    let lower = stmt.trim_start().to_ascii_lowercase();
    lower.starts_with("set ")
        || lower.starts_with("select pg_catalog.set_config(")
        || lower.starts_with("create extension")
        || lower.starts_with("comment on extension")
        || lower.starts_with("create schema extensions")
}

impl PostgresEngine {
    /// Loads a SQL export (`pg_dump` plain format) into a new database made with `key`, then
    /// syncs the catalog and builds the lens. The whole load is one `owner` transaction: a
    /// failure leaves no database behind.
    pub async fn import_sql(
        &self,
        new: &NewDatabase,
        key: &PseudonymKey,
        sql: &str,
        timeout: Duration,
        sync: &dyn CatalogSync,
    ) -> Result<CreatedDatabase, EngineError> {
        let created = self.create_database(new, key).await?;
        match self.load(&created.database, sql, timeout, sync).await {
            Ok(()) => Ok(created),
            Err(e) => {
                let _ = self.drop_database(&created.database).await;
                Err(e)
            }
        }
    }

    async fn load(
        &self,
        db: &DatabaseRef,
        sql: &str,
        timeout: Duration,
        sync: &dyn CatalogSync,
    ) -> Result<(), EngineError> {
        let state = self.resolve(db).await?;
        let _gate = self.enter(&state).await?;
        let _ops = state.ops.lock().await;
        let pool = self.pool(&state, RoleKind::Owner);
        let mut lease = pool.acquire(self).await?;
        let loaded = async {
            let ms = timeout.as_millis().clamp(1, i32::MAX as u128);
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
                "begin; set local statement_timeout = {ms}"
            )))
            .execute(lease.conn())
            .await
            .map_err(|e| internal("begin the import", e))?;
            let mut pos = 0;
            while pos < sql.len() {
                // A psql meta-command (`\restrict ...`) at a statement border: skip the line.
                let start = split::skip_blanks_and_comments(sql, pos);
                if sql[start..].starts_with('\\') {
                    pos = sql[start..]
                        .find('\n')
                        .map(|i| start + i + 1)
                        .unwrap_or(sql.len());
                    continue;
                }
                let Some(piece) = split::next(sql, pos) else {
                    break;
                };
                pos = piece.end;
                let stmt = piece.text;
                if stmt.is_empty() || skipped(stmt) {
                    continue;
                }
                #[cfg(test)]
                let allow = self.allow_transaction_control.load(Ordering::SeqCst);
                #[cfg(not(test))]
                let allow = false;
                let _ = Ordering::SeqCst;
                if !allow && split::is_transaction_control(stmt) {
                    return Err(EngineError::StatementNotAllowed(
                        "transaction_control".to_string(),
                    ));
                }
                if split::is_copy_from_stdin(stmt) {
                    // The data runs from the next line to a line `\.`.
                    let data_start = sql[pos..]
                        .find('\n')
                        .map(|i| pos + i + 1)
                        .unwrap_or(sql.len());
                    let end_marker = sql[data_start..]
                        .match_indices("\\.")
                        .find(|(i, _)| {
                            let at = data_start + i;
                            (at == data_start || sql.as_bytes()[at - 1] == b'\n')
                                && matches!(
                                    sql.as_bytes().get(at + 2),
                                    None | Some(b'\n') | Some(b'\r')
                                )
                        })
                        .map(|(i, _)| data_start + i)
                        .ok_or_else(|| EngineError::Sql {
                            code: "22P04".to_string(),
                            message: "a COPY block of the export has no end".to_string(),
                            in_routine: false,
                        })?;
                    let mut copy = lease
                        .conn()
                        .copy_in_raw(stmt)
                        .await
                        .map_err(errors::untrusted)?;
                    copy.send(&sql.as_bytes()[data_start..end_marker])
                        .await
                        .map_err(errors::untrusted)?;
                    copy.finish().await.map_err(errors::untrusted)?;
                    pos = sql[end_marker..]
                        .find('\n')
                        .map(|i| end_marker + i + 1)
                        .unwrap_or(sql.len());
                    continue;
                }
                sqlx::query(sqlx::AssertSqlSafe(stmt.to_string()))
                    .persistent(false)
                    .execute(lease.conn())
                    .await
                    .map_err(errors::untrusted)?;
            }
            // The import must not leave its transaction (the same check as after a statement).
            let open = sqlx::query("select pg_catalog.now() = pg_catalog.statement_timestamp()")
                .persistent(false)
                .fetch_one(lease.conn())
                .await
                .map(|r| {
                    use sqlx::Row;
                    !r.get::<bool, _>(0)
                })
                .unwrap_or(false);
            if !open {
                return Err(EngineError::TransactionEnded);
            }
            catalog::read(lease.conn()).await?;
            sqlx::raw_sql("commit")
                .execute(lease.conn())
                .await
                .map_err(errors::untrusted)?;
            Ok(())
        }
        .await;
        match loaded {
            Ok(()) => lease.release(self).await,
            Err(e) => {
                lease.close().await;
                return Err(e);
            }
        }
        let _lens = state.lens.write().await;
        setup::sync_and_rebuild(self, &state, sync, false).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pg_dump_checks_the_certificate_as_the_platform_does() {
        assert_eq!(
            tls_env(
                "postgres://ruum_dbhost:pw@data-rw.ruum-data.svc.cluster.local:5432/postgres\
                 ?sslmode=verify-full&sslrootcert=/data-ca/ca.crt"
            ),
            [
                ("PGSSLMODE", "verify-full".to_string()),
                ("PGSSLROOTCERT", "/data-ca/ca.crt".to_string()),
            ]
        );
        assert_eq!(
            tls_env("postgres://a:b@localhost/postgres?sslmode=disable"),
            [("PGSSLMODE", "disable".to_string())]
        );
        assert!(tls_env("postgres://a:b@localhost/postgres?host=x").is_empty());
    }
}
