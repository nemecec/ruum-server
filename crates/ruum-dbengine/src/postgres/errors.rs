//! Errors of the Postgres engine.
//!
//! The text of an engine error is sanitized here already (decision 0004-8): `EngineError::Sql`
//! holds the SQLSTATE and the primary message only, never `DETAIL`, `HINT` or `CONTEXT`, which
//! carry row values (`Key (email)=(...)`, `Failing row contains (...)`). The query layer
//! replaces the text with a fixed one per SQLSTATE for agents and people without `manage`, and
//! shows no object name of an error that came from inside a function or a trigger
//! (`in_routine`).

use crate::error::EngineError;

/// Why a platform statement failed (never shown to a caller with the SQL).
pub(crate) fn internal(context: &str, e: sqlx::Error) -> EngineError {
    match &e {
        sqlx::Error::Database(db) => EngineError::Internal(format!(
            "{context}: {} ({})",
            db.message(),
            db.code().unwrap_or_default()
        )),
        _ => EngineError::Internal(format!("{context}: {e}")),
    }
}

/// The SQLSTATE of an error, if it is a database error.
pub(crate) fn sqlstate(e: &sqlx::Error) -> Option<String> {
    match e {
        sqlx::Error::Database(db) => db.code().map(|c| c.into_owned()),
        _ => None,
    }
}

/// The message of the server that was over the limit of the connection (deep review 1, SQL-2;
/// `session::message_limit`).
fn large_message(e: &sqlx::Error) -> Option<&sqlx::postgres::PgMessageTooLarge> {
    match e {
        sqlx::Error::Io(io) => io.get_ref()?.downcast_ref(),
        _ => None,
    }
}

/// Whether a row of the result was over the message limit.
pub(crate) fn is_large_row(e: &sqlx::Error) -> bool {
    large_message(e).is_some_and(|m| m.format == b'D')
}

/// Whether the connection broke (the server ended it, the socket closed).
pub(crate) fn is_connection_lost(e: &sqlx::Error) -> bool {
    match e {
        sqlx::Error::Io(_) | sqlx::Error::Protocol(_) | sqlx::Error::Tls(_) => true,
        sqlx::Error::Database(db) => matches!(
            db.code().as_deref(),
            Some("57P01" | "57P02" | "57P03" | "08000" | "08003" | "08006")
        ),
        _ => false,
    }
}

/// Maps the error of a `COMMIT` or `ROLLBACK`, which can run tenant code (a deferred trigger). A
/// large error text means that the transaction rolled back. After any other large message (a
/// notice) the server may still commit, so the outcome is open, as after a lost connection.
pub(crate) fn at_end(e: sqlx::Error) -> EngineError {
    match large_message(&e) {
        Some(m) if m.format != b'E' => EngineError::NotReady,
        _ => untrusted(e),
    }
}

/// Maps the error of an untrusted statement (a query or a statement of a migration's `up`).
pub(crate) fn untrusted(e: sqlx::Error) -> EngineError {
    if let Some(m) = large_message(&e) {
        // Not a lost connection: the same statement fails again (`program_limit_exceeded`).
        return EngineError::Sql {
            code: "54000".to_string(),
            message: m.to_string(),
            in_routine: false,
        };
    }
    if is_connection_lost(&e) {
        // The drain of a TEMPLATE copy ended the session (decision 0004-27): retry.
        return EngineError::NotReady;
    }
    let sqlx::Error::Database(db) = &e else {
        return EngineError::Internal(e.to_string());
    };
    let code = db.code().map(|c| c.into_owned()).unwrap_or_default();
    let message = db.message().to_string();
    // A `CONTEXT` means the error came from inside a function or a trigger: tenant code may have
    // chosen its text, SQLSTATE and fields (review-Q-2-2 P-2).
    let in_routine = db
        .try_downcast_ref::<sqlx::postgres::PgDatabaseError>()
        .is_some_and(|pg| pg.r#where().is_some());
    match code.as_str() {
        "57014" if message.contains("statement timeout") => EngineError::Timeout,
        "55P03" if message.contains("lock timeout") => EngineError::Timeout,
        // Cancelled by the drain of a copy ("canceling statement due to user request").
        "57014" => EngineError::NotReady,
        "25006" => EngineError::ReadOnly,
        // A refusal view of the lens: the relation would run tenant code on the real rows
        // (review-Q-2-s21-2 R-1, `lens::refusal_view_sql`). The planner raised it, not tenant code.
        "22P02"
            if !in_routine && message.ends_with(&format!("\"{}\"", super::lens::REFUSAL_TEXT)) =>
        {
            EngineError::StatementNotAllowed("tenant_code_on_live".to_string())
        }
        "42501" => EngineError::PermissionDenied(message),
        "42601" if message.contains("cannot insert multiple commands") => {
            EngineError::MultipleStatements
        }
        _ => EngineError::Sql {
            code,
            message,
            in_routine,
        },
    }
}
