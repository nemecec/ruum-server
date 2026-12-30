//! The statement rules of the query API (card Q-1; `queryDatabase` "Statements that never run"
//! and "Table names" in `contracts/openapi.yaml`; decisions 0004-34 d and 0004-35 a, b) and the
//! normalized statement of the query log (decisions 0004-9 and 0004-24).
//!
//! These checks are a first line only: the engine sessions hold every rule even when a statement
//! gets past them (`docs/STEP2.md` "The engine security model"). They run before the engine, in
//! this order:
//!
//! 1. The statement must tokenize in the dialect of the database's engine (`sqlparser`,
//!    `PostgreSqlDialect` or `SQLiteDialect`). A statement that does not is refused (fail
//!    closed).
//! 2. Exactly one statement: an empty request or a second statement is `validation_failed`.
//! 3. Transaction control (`BEGIN`, `START TRANSACTION`, `COMMIT`, `END`, `ROLLBACK`, `ABORT`,
//!    `SAVEPOINT`, `RELEASE`, `PREPARE TRANSACTION`, ...) is `statement_not_allowed` with the
//!    hint `remove_transaction_control`.
//! 4. `SET` (also `SET LOCAL`, `SET ROLE`, `SET SESSION AUTHORIZATION`), `RESET` and `DISCARD`
//!    are refused; so is `set_config` anywhere in the statement.
//! 5. Any name that starts with `ruum_` (the platform's schemas and objects) is refused. On
//!    Postgres, a Unicode-escaped name (`U&"..."`, also with `UESCAPE`) is refused first: the
//!    name rules compare the text of a word, and Postgres reads `U&"set\005fconfig"` as
//!    `set_config` (review Q-1, R-1).
//! 6. `public.` (Postgres) or `main.` (SQLite) before a name is refused with the hint
//!    `unqualified_names`. The server never rewrites a name. `pg_catalog`, `information_schema`
//!    and `extensions` may be named.
//! 7. On SQLite: `load_extension`, `readfile` and `writefile` anywhere.
//! 8. The statement must parse; one that does not is refused (fail closed).
//! 9. Only these statement kinds run: queries (`SELECT`, `WITH`, `VALUES`), `INSERT`, `UPDATE`,
//!    `DELETE`, `MERGE`, `TRUNCATE`, `EXPLAIN` of one of them, and schema changes (`CREATE` and
//!    `ALTER` of tables, views, indexes, sequences, types, domains, functions and triggers; their
//!    `DROP`; `COMMENT ON`; `ALTER TABLE ... RENAME`). On SQLite also `PRAGMA` of the read-only
//!    allow-list. Every other kind (roles, `GRANT`, `REVOKE`, schemas, databases, extensions,
//!    `COPY`, `CALL`, `DO`, `ATTACH`, `DETACH`, `VACUUM`, `LISTEN`, ...) is refused. A query
//!    with a data-modifying `WITH` (`WITH x AS (DELETE ... RETURNING ...) SELECT ...`) counts
//!    as a write.
//! 10. No write and no schema change of a catalog relation (review Q-1-3, N-B; backlog
//!     2026-11-09 S-12). On Postgres, the target of an `INSERT`, `UPDATE`, `DELETE`, `MERGE` or
//!     `TRUNCATE` (also inside `WITH` and `EXPLAIN`), and the object of a schema change, may not
//!     be in `pg_catalog`, `information_schema` or a `pg_*` schema (`pg_toast`, `pg_temp`, ...),
//!     and an unqualified one may not start with `pg_`: Postgres looks in `pg_catalog` first,
//!     so `UPDATE pg_settings` is `set_config` under another name (`pg_settings` has a rewrite
//!     rule that calls it). The query of `CREATE TABLE ... AS` and `CREATE VIEW ... AS` is
//!     walked too (backlog 2026-11-09 S-16). On SQLite, the target may not be `sqlite_schema`,
//!     `sqlite_master` or their `temp` forms. Reads of the catalog still run. The rule checks
//!     names, not resolved relations: a manager can make `create view s as select * from
//!     pg_settings` and an editor can then `update s ...`; the engine's revoke of `set_config`
//!     holds that line (backlog 2026-11-09 S-17).
//!
//! `set_config` inside a function body or a `DO` block is out of the parser's reach: the engine
//! holds that line (card E-2). A `DO` block does not parse, so it is refused here anyway.
//!
//! The parse runs on a thread with a large stack: a hostile statement of 100 000 characters can
//! nest deeply (a long chain of operators), and both the parse and the drop of its syntax tree
//! recurse. A thread cannot be stopped, so the work of the parser is bounded before it starts:
//! every parse of a tenant's SQL goes through [`parse_sql`] or checks [`parse_work_is_bounded`]
//! first (deep review 1, SQL-1).

use crate::error::ErrorCode;
use ruum_dbengine::EngineKind;
use sqlparser::ast::{
    AlterColumnOperation, AlterIndexOperation, AlterTableOperation, AlterTypeOperation,
    ArrayElemTypeDef, ColumnOption, CommentObject, DataType, Expr, FromTable, FunctionArguments,
    ObjectName, ObjectType, Query, SetExpr, Statement, TableConstraint, TableFactor, TableObject,
    TableWithJoins,
};
use sqlparser::dialect::{Dialect, PostgreSqlDialect, SQLiteDialect};
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, Tokenizer};

/// The text the query log stores for a statement that does not parse (decision 0004-9).
pub const UNPARSED: &str = "<unparsed statement>";

/// The hint of a refused transaction-control statement (decision 0004-35).
pub const HINT_TRANSACTION_CONTROL: &str = "remove_transaction_control";
/// The hint of a refused `public.` or `main.` before a name (decision 0004-35 b).
pub const HINT_UNQUALIFIED_NAMES: &str = "unqualified_names";
/// The hint of a public query referencing a table or view outside `public_schema` (card V-1b).
pub const HINT_TABLE_NOT_IN_PUBLIC_SCHEMA: &str = "table_not_in_public_schema";
/// The hint of a public query referencing a hidden (`personal`/`secret`/unconfirmed) column
/// outside plain top-level `SELECT` projection (card V-1b).
pub const HINT_HIDDEN_COLUMN_NOT_QUERYABLE: &str = "hidden_column_not_queryable";
/// The hint of a statement kind or feature refused on the public query path (card V-1b).
pub const HINT_PUBLIC_QUERY_NOT_ALLOWED: &str = "public_query_not_allowed";

/// The stack of the parse thread (see the module docs).
const PARSE_STACK_BYTES: usize = 64 * 1024 * 1024;

/// The read-only `PRAGMA`s of SQLite that a statement may run (decision 0004-2).
pub const SQLITE_PRAGMA_ALLOW_LIST: &[&str] = &[
    "table_info",
    "table_xinfo",
    "table_list",
    "index_list",
    "index_info",
    "index_xinfo",
    "foreign_key_list",
];

/// What a statement that may run does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatementKind {
    /// Reads only (as far as the parser can tell; the engine has the last word).
    Read,
    /// Changes rows.
    Write,
    /// Changes the schema (DDL). A person with `manage` runs it through the engine's migration
    /// path (wave decision 3).
    SchemaChange,
}

/// The error code of a refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefusalCode {
    /// `422 validation_failed`: no statement, or more than one.
    ValidationFailed,
    /// `422 statement_not_allowed`.
    StatementNotAllowed,
}

impl RefusalCode {
    pub fn as_str(self) -> &'static str {
        self.error_code().as_str()
    }

    /// The shared error code of the answer.
    pub fn error_code(self) -> ErrorCode {
        match self {
            RefusalCode::ValidationFailed => ErrorCode::ValidationFailed,
            RefusalCode::StatementNotAllowed => ErrorCode::StatementNotAllowed,
        }
    }
}

/// Why a statement does not run. The texts name the rule, never a value of the statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub code: RefusalCode,
    pub message: String,
    pub hint: Option<String>,
}

impl Refusal {
    fn not_allowed(message: impl Into<String>, hint: Option<&str>) -> Refusal {
        Refusal {
            code: RefusalCode::StatementNotAllowed,
            message: message.into(),
            hint: hint.map(str::to_string),
        }
    }

    fn validation(message: impl Into<String>, hint: &str) -> Refusal {
        Refusal {
            code: RefusalCode::ValidationFailed,
            message: message.into(),
            hint: Some(hint.to_string()),
        }
    }
}

/// The outcome of [`analyze`]: the verdict, the normalized statement for the query log, and
/// the relation names and kind flags for statement approvals (card A-2W, U2A-2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Analysis {
    pub verdict: Result<StatementKind, Refusal>,
    /// Every literal replaced by `$L1`, `$L2`, ... and every comment removed; [`UNPARSED`] when
    /// the statement does not parse.
    pub normalized: String,
    /// The relations that a write or a schema change names as its targets, for the approval of an
    /// agent's statement (card A2W): as the engine stores the names, with the schema when the
    /// statement gives one (`extensions.x`), in order of appearance without duplicates. Empty for
    /// a read or a refused statement.
    pub tables: Vec<String>,
    /// The statement is a `DROP` (`ApprovalReason::Drop`).
    pub is_drop: bool,
    /// The statement is a `TRUNCATE`.
    pub truncate: Option<Truncate>,
    /// The normalized text hides a literal (a text, a number, or on SQLite a name in double
    /// quotes).
    pub hides_literal: bool,
}

/// The two forms of a `TRUNCATE` for an agent (card A2W).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Truncate {
    /// `TRUNCATE [TABLE] [ONLY] <name>, ...` without a schema and without an option.
    Plain,
    /// `CASCADE`, `RESTART IDENTITY`, `<name> *`, `<schema>.<name>`, ...
    Other,
}

impl Analysis {
    /// The analysis of a statement that never runs.
    pub fn refused(refusal: Refusal) -> Analysis {
        Analysis {
            verdict: Err(refusal),
            normalized: UNPARSED.to_string(),
            tables: Vec::new(),
            is_drop: false,
            truncate: None,
            hides_literal: false,
        }
    }
}

/// Checks one statement against the rules (see the module docs) and normalizes it, in the
/// dialect of `engine`.
pub fn analyze(engine: EngineKind, sql: &str) -> Analysis {
    let sql = sql.to_string();
    let run = move || analyze_here(engine, &sql);
    match std::thread::Builder::new()
        .name("ruum-sql-parse".into())
        .stack_size(PARSE_STACK_BYTES)
        .spawn(run)
        .map(|h| h.join())
    {
        Ok(Ok(analysis)) => analysis,
        // The thread could not start or the parser panicked: refuse (fail closed).
        _ => Analysis::refused(unparsed()),
    }
}

fn dialect(engine: EngineKind) -> Box<dyn Dialect> {
    match engine {
        EngineKind::Postgres => Box::new(PostgreSqlDialect {}),
        EngineKind::Sqlite => Box::new(SQLiteDialect {}),
    }
}

/// The most work, in tokens that the parser reads, of one statement (see
/// [`parse_work_is_bounded`]). Measured (docs/STEP2.md, "The numbers of SQL-SAFE"): it takes the
/// 100 000 characters that a query may have with three levels of nested `IN (...)`, in under 0.1 s.
const PARSE_WORK_LIMIT: u64 = 500_000;
/// A longer text (a migration) may cost this many reads of each token.
const PARSE_WORK_PER_TOKEN: u64 = 8;

/// Whether the parser can read `tokens` in bounded time (deep review 1, SQL-1).
///
/// `sqlparser` 0.63 parses the text in `IN ( ... )` as a query first and, when that fails, once
/// more as a list; `POSITION ( ... )` first in its `IN` form and once more as a function call. It
/// keeps no memory of the failed attempt, so each nested level doubles the work: 22 levels in 500
/// characters are four million parses, on a thread that nothing can stop. This counts the reads
/// in the worst case: a token below `n` such parentheses is read `2^n` times. The other
/// speculative parses of 0.63 remember their failures (`failed_*_positions`) or fail before they
/// read a nested expression; check them again at every update of `sqlparser`.
pub(crate) fn parse_work_is_bounded(tokens: &[Token]) -> bool {
    // One entry per open parenthesis: whether its content can be parsed twice.
    let mut open: Vec<bool> = Vec::new();
    let mut doublings: u32 = 0;
    let mut twice = false;
    let mut count: u64 = 0;
    let mut work: u64 = 0;
    for t in tokens {
        if matches!(t, Token::Whitespace(_) | Token::EOF) {
            continue;
        }
        count += 1;
        work = work.saturating_add(1u64.checked_shl(doublings).unwrap_or(u64::MAX));
        match t {
            Token::LParen => {
                open.push(twice);
                doublings += u32::from(twice);
            }
            Token::RParen => doublings -= u32::from(open.pop() == Some(true)),
            _ => {}
        }
        twice = matches!(t, Token::Word(w) if w.quote_style.is_none()
            && (w.value.eq_ignore_ascii_case("in") || w.value.eq_ignore_ascii_case("position")));
    }
    work <= PARSE_WORK_LIMIT.max(count.saturating_mul(PARSE_WORK_PER_TOKEN))
}

/// The refusal of a statement over [`parse_work_is_bounded`].
fn too_nested() -> Refusal {
    Refusal::not_allowed(
        "the statement nests too many IN (...) or POSITION (...) expressions for the server to \
         check it",
        Some("use a join, or fewer levels of nested IN (...)"),
    )
}

/// The syntax tree of a tenant's SQL. The only way to parse it outside [`analyze`]: the work of
/// the parser is checked first ([`parse_work_is_bounded`]).
pub(crate) fn parse_sql(engine: EngineKind, sql: &str) -> Result<Vec<Statement>, Refusal> {
    let dialect = dialect(engine);
    let tokens = Tokenizer::new(&*dialect, sql)
        .with_unescape(false)
        .tokenize()
        .map_err(|_| unparsed())?;
    if !parse_work_is_bounded(&tokens) {
        return Err(too_nested());
    }
    Parser::parse_sql(&*dialect, sql).map_err(|_| unparsed())
}

fn unparsed() -> Refusal {
    Refusal::not_allowed(
        "the server could not parse the statement, and it runs only statements that it can check",
        Some(
            "check the syntax for this database's engine; DO blocks do not run; on SQLite, quote \
             the table name of a PRAGMA, as in pragma table_info('plants')",
        ),
    )
}

/// [`analyze`] on the current thread.
fn analyze_here(engine: EngineKind, sql: &str) -> Analysis {
    let dialect = dialect(engine);
    let tokens = match Tokenizer::new(&*dialect, sql)
        .with_unescape(false)
        .tokenize()
    {
        Ok(t) => t,
        Err(_) => {
            return Analysis::refused(unparsed());
        }
    };
    if !parse_work_is_bounded(&tokens) {
        return Analysis::refused(too_nested());
    }
    let parsed = Parser::parse_sql(&*dialect, sql).ok();
    let normalized = match &parsed {
        Some(_) => normalize_tokens(engine, &tokens),
        None => UNPARSED.to_string(),
    };
    let verdict = check(engine, &tokens, parsed.as_deref());
    let mut analysis = Analysis {
        verdict,
        normalized,
        tables: Vec::new(),
        is_drop: false,
        truncate: None,
        hides_literal: tokens.iter().any(|t| is_literal(engine, t)),
    };
    if analysis.verdict.is_ok()
        && let Some([statement]) = parsed.as_deref()
    {
        analysis.tables = target_relations(engine, statement);
        analysis.is_drop = matches!(
            statement,
            Statement::Drop { .. }
                | Statement::DropFunction(_)
                | Statement::DropTrigger(_)
                | Statement::DropDomain(_)
        );
        if let Statement::Truncate(t) = statement {
            analysis.truncate = Some(truncate_form(t));
        }
    }
    analysis
}

/// [`Truncate`] of a `TRUNCATE`. Every field of the syntax tree is named, so a new option of the
/// parser stops the build here.
fn truncate_form(t: &sqlparser::ast::Truncate) -> Truncate {
    let sqlparser::ast::Truncate {
        table_names,
        partitions,
        table: _,
        if_exists,
        identity,
        cascade,
        on_cluster,
    } = t;
    let plain = partitions.is_none()
        && !if_exists
        && identity.is_none()
        && cascade.is_none()
        && on_cluster.is_none()
        && !table_names.is_empty()
        && table_names.iter().all(|t| {
            // A name with a dot or a quote in it is written another way in `Analysis::tables`.
            let simple = |i: &sqlparser::ast::Ident| !i.value.contains(['.', '"']);
            !t.has_asterisk && t.name.0.len() == 1 && t.name.0[0].as_ident().is_some_and(simple)
        });
    if plain {
        Truncate::Plain
    } else {
        Truncate::Other
    }
}

/// The words of a statement in lower case (names and keywords; no comment, and no literal but a
/// text on SQLite, which can be a name there), for the
/// tables that it can mean (card A2W: an approval binds their form). A name is as the catalog has
/// it: a doubled quote inside a quoted name is one quote, and Postgres cuts a name after 63 bytes.
pub fn statement_words(engine: EngineKind, sql: &str) -> std::collections::BTreeSet<String> {
    let stored = |name: &str| stored_length(engine, name).to_lowercase();
    Tokenizer::new(&*dialect(engine), sql)
        .with_unescape(true)
        .tokenize()
        .unwrap_or_default()
        .iter()
        .filter_map(|t| match t {
            Token::Word(w) => Some(stored(&w.value)),
            Token::DoubleQuotedString(s) => Some(stored(s)),
            // SQLite takes `from 'orders'` as the name of a table.
            Token::SingleQuotedString(s) if engine == EngineKind::Sqlite => Some(stored(s)),
            _ => None,
        })
        .collect()
}

/// Whether a name has Unicode escapes, so that no check of words knows what it means. A query with one
/// never runs ([`check_unicode_names`]); a migration of an agent with `manage` can have one.
fn has_escaped_name(engine: EngineKind, sql: &str) -> bool {
    engine == EngineKind::Postgres
        && Tokenizer::new(&*dialect(engine), sql)
            .with_unescape(false)
            .tokenize()
            .is_ok_and(|tokens| check_unicode_names(&tokens).is_err())
}

/// The names that a change can use as a function, in lower case: a name before `(`, or after a dot
/// (`t.f` is `f(t)` on Postgres) or `=` (the parts of a type). A name of a table or a column that has
/// the form counts too: too much, never too little. `None` for a change that starts no function: it
/// only drops things, comments on them or makes views (the lens reads a view with a function of the
/// tenant as refused).
pub fn called_names(engine: EngineKind, sql: &str) -> Option<std::collections::BTreeSet<String>> {
    let starts_nothing = read_statements(engine, sql, |all| {
        all.iter().all(|s| match s {
            Statement::CreateView(c) => !c.materialized,
            Statement::Drop { .. }
            | Statement::DropFunction(_)
            | Statement::DropTrigger(_)
            | Statement::DropDomain(_)
            | Statement::Comment { .. } => true,
            _ => false,
        })
    });
    if starts_nothing == Some(true) {
        return None;
    }
    let tokens = Tokenizer::new(&*dialect(engine), sql)
        .with_unescape(true)
        .tokenize()
        .unwrap_or_default();
    let tokens = significant(&tokens);
    let names = (0..tokens.len())
        .filter_map(|i| {
            let name = match tokens[i] {
                Token::Word(w) => &w.value,
                Token::DoubleQuotedString(s) => s,
                _ => return None,
            };
            let called = matches!(tokens.get(i + 1), Some(Token::LParen))
                || i > 0 && matches!(tokens[i - 1], Token::Period | Token::Eq);
            called.then(|| stored_length(engine, name).to_lowercase())
        })
        .collect();
    Some(names)
}

/// Whether the statement holds the word `CASCADE` outside `ON DELETE CASCADE` and `ON UPDATE
/// CASCADE` (card A2W). A new column with this name counts too: that refuses too much, never too
/// little.
pub fn drops_with_cascade(engine: EngineKind, sql: &str) -> bool {
    let tokens = Tokenizer::new(&*dialect(engine), sql)
        .with_unescape(false)
        .tokenize()
        .unwrap_or_default();
    let tokens = significant(&tokens);
    let word = |i: Option<usize>| keyword(i.and_then(|i| tokens.get(i)));
    (0..tokens.len()).any(|i| {
        word(Some(i)).as_deref() == Some("CASCADE")
            && !(matches!(word(i.checked_sub(1)).as_deref(), Some("DELETE" | "UPDATE"))
                && word(i.checked_sub(2)).as_deref() == Some("ON"))
    })
}

/// How an agent's schema change could give the values of a `secret` column another place or name,
/// where they have no class yet (card A2W). In order: a stricter one covers the ones before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SecretReach {
    /// It moves no value: a new empty table, a view (the lens masks it), an index, a `DROP`, ...
    Nothing,
    /// It renames or retypes what it names, so the column loses its class.
    Names,
    /// It reads or writes rows (a statement of a migration) or takes the defaults of a table, also
    /// through a view.
    Rows,
    /// It fills a table or a column with the result of an expression, or makes code that runs
    /// later: views and functions can bring a value from any table.
    Everything,
}

/// The [`SecretReach`] of the statements of `sql`: a list of the forms that are known to be safe;
/// every other form, and a text that does not parse, is [`SecretReach::Everything`].
pub fn secret_reach(engine: EngineKind, sql: &str) -> SecretReach {
    if has_escaped_name(engine, sql) {
        return SecretReach::Everything;
    }
    read_statements(engine, sql, |all| {
        all.iter()
            .map(statement_reach)
            .max()
            .unwrap_or(SecretReach::Nothing)
    })
    .unwrap_or(SecretReach::Everything)
}

/// Whether a new table takes the defaults of another one (`LIKE`, `INHERITS`, `PARTITION OF`),
/// which neither the statement nor the fingerprint of an approval shows. Also `true` for a text
/// that does not parse.
pub fn copies_defaults(engine: EngineKind, sql: &str) -> bool {
    read_statements(engine, sql, |all| {
        all.iter()
            .any(|s| matches!(s, Statement::CreateTable(c) if takes_defaults(c)))
    })
    .unwrap_or(true)
}

fn takes_defaults(c: &sqlparser::ast::CreateTable) -> bool {
    c.like.is_some() || c.inherits.is_some() || c.partition_of.is_some()
}

/// `read` over the parsed statements, on a stack that a hostile text does not overflow. `None` when
/// it does not parse.
pub(in crate::databases) fn read_statements<R: Send>(
    engine: EngineKind,
    sql: &str,
    read: impl FnOnce(&[Statement]) -> R + Send,
) -> Option<R> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("ruum-sql-parse".into())
            .stack_size(PARSE_STACK_BYTES)
            .spawn_scoped(scope, move || {
                parse_sql(engine, sql).ok().map(|all| read(&all))
            })
            .ok()?
            .join()
            .ok()?
    })
}

fn statement_reach(statement: &Statement) -> SecretReach {
    use SecretReach::*;
    match statement {
        Statement::CreateTable(c) if c.query.is_none() && c.clone.is_none() => {
            // The default of a secret column is one of its values; also through a view.
            if takes_defaults(c) { Rows } else { Nothing }
        }
        Statement::CreateView(c) if !c.materialized => Nothing,
        Statement::CreateDomain(d) if d.default.as_ref().is_none_or(is_plain_default) => Nothing,
        Statement::CreateIndex(_)
        | Statement::AlterIndex { .. }
        | Statement::CreateSequence { .. }
        | Statement::CreateType { .. }
        | Statement::AlterType(_)
        | Statement::Comment { .. }
        | Statement::Drop { .. }
        | Statement::DropFunction(_)
        | Statement::DropTrigger(_)
        | Statement::DropDomain(_) => Nothing,
        Statement::RenameTable(_) => Names,
        Statement::AlterTable(a) => a
            .operations
            .iter()
            .map(alter_reach)
            .max()
            .unwrap_or(Everything),
        Statement::Query(q) if !query_has_into(q) => Rows,
        Statement::Insert(_)
        | Statement::Update(_)
        | Statement::Delete(_)
        | Statement::Merge(_)
        | Statement::Truncate(_) => Rows,
        _ => Everything,
    }
}

fn alter_reach(op: &AlterTableOperation) -> SecretReach {
    use SecretReach::*;
    match op {
        AlterTableOperation::AddColumn { column_def, .. } => {
            let safe = column_def.options.iter().all(|o| match &o.option {
                ColumnOption::Default(e) => is_plain_default(e),
                ColumnOption::Null
                | ColumnOption::NotNull
                | ColumnOption::PrimaryKey(_)
                | ColumnOption::Unique(_)
                | ColumnOption::ForeignKey(_)
                | ColumnOption::Check(_)
                | ColumnOption::Collation(_) => true,
                _ => false,
            });
            if safe { Nothing } else { Everything }
        }
        AlterTableOperation::AddConstraint { .. }
        | AlterTableOperation::DropConstraint { .. }
        | AlterTableOperation::RenameConstraint { .. }
        | AlterTableOperation::ValidateConstraint { .. }
        | AlterTableOperation::DropColumn { .. } => Nothing,
        AlterTableOperation::AlterColumn { op, .. } => match op {
            AlterColumnOperation::SetNotNull
            | AlterColumnOperation::DropNotNull
            | AlterColumnOperation::SetDefault { .. }
            | AlterColumnOperation::DropDefault => Nothing,
            AlterColumnOperation::SetDataType { using: None, .. } => Names,
            _ => Everything,
        },
        AlterTableOperation::RenameColumn { .. } | AlterTableOperation::RenameTable { .. } => Names,
        _ => Everything,
    }
}

/// The code that a change can run although no word of it says so, in the tables that it names and in
/// those that they refer to with a foreign key. In order: each covers the ones before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RowCode {
    /// None by itself; what the change does with rows is its [`SecretReach`].
    Nothing,
    /// The code of its own tables: Postgres writes a table again and with it the indexes, or reads
    /// its checks.
    Own,
    /// Rows are written, so Postgres looks up the referred rows with a query of its own: there only
    /// what the plan of the query reads counts.
    Referred,
    /// Postgres goes through the rows of the tables on both sides of a foreign key.
    Both,
}

/// The [`RowCode`] of `sql`. A list of the forms that run less than [`RowCode::Both`], measured on
/// Postgres 17; every other form, and a text that does not parse, is `Both`.
pub fn row_code(engine: EngineKind, sql: &str) -> RowCode {
    read_statements(engine, sql, |all| {
        all.iter()
            .map(statement_row_code)
            .max()
            .unwrap_or(RowCode::Nothing)
    })
    .unwrap_or(RowCode::Both)
}

fn statement_row_code(statement: &Statement) -> RowCode {
    use RowCode::*;
    match statement {
        Statement::AlterTable(a) => a
            .operations
            .iter()
            .map(alter_row_code)
            .max()
            .unwrap_or(Both),
        Statement::CreateTable(c) if c.query.is_none() && c.clone.is_none() => Nothing,
        Statement::CreateView(c) if !c.materialized => Nothing,
        Statement::AlterIndex {
            operation: AlterIndexOperation::RenameIndex { .. },
            ..
        } => Nothing,
        Statement::AlterType(a) => match a.operation {
            AlterTypeOperation::Rename(_)
            | AlterTypeOperation::AddValue(_)
            | AlterTypeOperation::RenameValue(_) => Nothing,
        },
        Statement::Query(q) if !query_has_into(q) && modifying_statements(q).is_empty() => Nothing,
        Statement::CreateIndex(_)
        | Statement::CreateDomain(_)
        | Statement::CreateSequence { .. }
        | Statement::CreateType { .. }
        | Statement::Comment { .. }
        | Statement::Drop { .. }
        | Statement::DropFunction(_)
        | Statement::DropTrigger(_)
        | Statement::DropDomain(_)
        | Statement::RenameTable(_)
        | Statement::Truncate(_) => Nothing,
        // Also a `DELETE`: it can set a column of another table to its default (`ON DELETE SET
        // DEFAULT`), and that column can refer to a third table.
        Statement::Query(_)
        | Statement::Insert(_)
        | Statement::Update(_)
        | Statement::Delete(_)
        | Statement::Merge(_) => Referred,
        _ => Both,
    }
}

fn alter_row_code(op: &AlterTableOperation) -> RowCode {
    use RowCode::*;
    match op {
        AlterTableOperation::AddColumn { column_def, .. } => {
            // Postgres writes the table again for a type with a check of its own (a domain) or a
            // sequence (`serial`), and for a default that differs from row to row.
            let of_type = if is_builtin_type(&column_def.data_type) {
                Nothing
            } else {
                Own
            };
            let options = column_def.options.iter().map(|o| match &o.option {
                ColumnOption::Default(e) if is_default_of(e, STABLE_DEFAULTS) => Nothing,
                ColumnOption::Null
                | ColumnOption::NotNull
                | ColumnOption::Unique(_)
                | ColumnOption::Check(_)
                | ColumnOption::Collation(_) => Nothing,
                ColumnOption::Default(_) | ColumnOption::PrimaryKey(_) => Own,
                _ => Both,
            });
            options.fold(of_type, RowCode::max)
        }
        AlterTableOperation::AddConstraint {
            constraint,
            not_valid,
        } => match constraint {
            // Postgres checks the rows of a new foreign key with a query over both tables.
            TableConstraint::ForeignKey(_) if !not_valid => Both,
            // These run only their own expression, which the change shows.
            TableConstraint::ForeignKey(_)
            | TableConstraint::Check(_)
            | TableConstraint::Unique(_)
            | TableConstraint::UniqueUsingIndex(_)
            | TableConstraint::Exclude(_) => Nothing,
            // As `SET NOT NULL`.
            TableConstraint::PrimaryKey(_) | TableConstraint::PrimaryKeyUsingIndex(_) => Own,
            _ => Both,
        },
        AlterTableOperation::DropConstraint { .. }
        | AlterTableOperation::RenameConstraint { .. }
        | AlterTableOperation::RenameColumn { .. }
        | AlterTableOperation::RenameTable { .. }
        | AlterTableOperation::DropColumn { .. } => Nothing,
        AlterTableOperation::AlterColumn { op, .. } => match op {
            AlterColumnOperation::DropNotNull
            | AlterColumnOperation::SetDefault { .. }
            | AlterColumnOperation::DropDefault => Nothing,
            // Postgres reads the checks of the table for it.
            AlterColumnOperation::SetNotNull => Own,
            // A new type also checks the foreign keys of the column again.
            _ => Both,
        },
        _ => Both,
    }
}

/// Whether a type is one of Postgres itself for sure. The parser also has names of other databases,
/// and a tenant can give such a name to a domain.
fn is_builtin_type(t: &DataType) -> bool {
    match t {
        DataType::Text
        | DataType::Varchar(_)
        | DataType::CharacterVarying(_)
        | DataType::CharVarying(_)
        | DataType::Char(_)
        | DataType::Character(_)
        | DataType::SmallInt(_)
        | DataType::Int(_)
        | DataType::Integer(_)
        | DataType::BigInt(_)
        | DataType::Int2(_)
        | DataType::Int4(_)
        | DataType::Int8(_)
        | DataType::Numeric(_)
        | DataType::Decimal(_)
        | DataType::Float(_)
        | DataType::Real
        | DataType::Float4
        | DataType::Float8
        | DataType::DoublePrecision
        | DataType::Bool
        | DataType::Boolean
        | DataType::Date
        | DataType::Time(..)
        | DataType::Timestamp(..)
        | DataType::Interval { .. }
        | DataType::Uuid
        | DataType::JSON
        | DataType::JSONB
        | DataType::Bytea => true,
        DataType::Array(ArrayElemTypeDef::SquareBracket(t, _)) => is_builtin_type(t),
        _ => false,
    }
}

/// The functions of a default that give one value for the whole statement.
const STABLE_DEFAULTS: &[&str] = &[
    "current_date",
    "current_time",
    "current_timestamp",
    "localtime",
    "localtimestamp",
    "now",
];

/// A default that reads no table: a value, or one of the functions that every table uses.
/// Postgres fills the existing rows of a new column with it.
fn is_plain_default(e: &Expr) -> bool {
    is_default_of(e, STABLE_DEFAULTS) || is_default_of(e, &["gen_random_uuid"])
}

/// Whether a default is a value or one of `functions` without an argument.
fn is_default_of(e: &Expr, functions: &[&str]) -> bool {
    match e {
        Expr::Value(_) => true,
        Expr::UnaryOp { expr, .. } | Expr::Cast { expr, .. } | Expr::Nested(expr) => {
            is_default_of(expr, functions)
        }
        Expr::Function(f) => {
            let no_argument = match &f.args {
                FunctionArguments::None => true,
                FunctionArguments::List(l) => l.args.is_empty(),
                FunctionArguments::Subquery(_) => false,
            };
            let name = name_parts(&f.name);
            no_argument && name.len() == 1 && functions.contains(&name[0].as_str())
        }
        _ => false,
    }
}

/// The tokens that are not whitespace or comments.
fn significant(tokens: &[Token]) -> Vec<&Token> {
    tokens
        .iter()
        .filter(|t| !matches!(t, Token::Whitespace(_) | Token::EOF))
        .collect()
}

/// The upper-case text of an unquoted word.
fn keyword(t: Option<&&Token>) -> Option<String> {
    match t {
        Some(Token::Word(w)) if w.quote_style.is_none() => Some(w.value.to_ascii_uppercase()),
        _ => None,
    }
}

/// The number of statements by the semicolons of the tokens (when the parse fails).
fn token_statements(sig: &[&Token]) -> usize {
    sig.split(|t| matches!(t, Token::SemiColon))
        .filter(|s| !s.is_empty())
        .count()
}

fn check(
    engine: EngineKind,
    tokens: &[Token],
    parsed: Option<&[Statement]>,
) -> Result<StatementKind, Refusal> {
    let sig = significant(tokens);
    // 2. Exactly one statement.
    let count = parsed.map_or_else(|| token_statements(&sig), <[Statement]>::len);
    if count == 0 {
        return Err(Refusal::validation(
            "the request holds no statement",
            "/sql: send one SQL statement",
        ));
    }
    if count > 1 {
        return Err(Refusal::validation(
            format!("send one statement per call; this request holds {count}"),
            "/sql: send each statement in its own call",
        ));
    }
    // 3. Transaction control (by the first words, so it holds also when the parse fails).
    let first = keyword(sig.first());
    let second = keyword(sig.get(1));
    let transaction = match first.as_deref() {
        Some("BEGIN" | "COMMIT" | "END" | "ROLLBACK" | "ABORT" | "SAVEPOINT" | "RELEASE") => true,
        Some("START" | "PREPARE") => second.as_deref() == Some("TRANSACTION"),
        _ => false,
    };
    if transaction {
        return Err(transaction_control());
    }
    // 4. Session statements.
    if matches!(first.as_deref(), Some("SET" | "RESET" | "DISCARD")) {
        return Err(session_statement());
    }
    // 4 to 7. Names anywhere in the statement.
    if engine == EngineKind::Postgres {
        check_unicode_names(tokens)?;
    }
    check_names(engine, &sig)?;
    // 8. The parse.
    let Some([statement]) = parsed else {
        return Err(unparsed());
    };
    // 9. The statement kinds that run.
    let kind = classify(engine, statement)?;
    // 10. No write to the catalog.
    check_catalog_targets(engine, statement)?;
    Ok(kind)
}

fn transaction_control() -> Refusal {
    Refusal::not_allowed(
        "transaction control (BEGIN, COMMIT, ROLLBACK, SAVEPOINT, ...) never runs: each call runs \
         in its own transaction",
        Some(HINT_TRANSACTION_CONTROL),
    )
}

fn session_statement() -> Refusal {
    Refusal::not_allowed(
        "SET (also SET LOCAL and SET ROLE), RESET, DISCARD and set_config never run: the \
         platform's options hold the limits of the call",
        Some(
            "leave the option out; the limits of one call go in the request (timeout_ms, max_rows)",
        ),
    )
}

/// Postgres reads `U&"..."` (optionally with `UESCAPE '<char>'`) as an identifier with Unicode
/// escapes, so `U&"set\005fconfig"` is `set_config`. The parser keeps such a name as the word
/// `U`, the operator `&` and a quoted word with the escapes still in it, so the word rules below
/// would compare the escaped text. Refuse every such name (fail closed). The check runs on the
/// full token list: with whitespace or a comment between `U`, `&` and the quoted word, Postgres
/// reads a column `U` and the operator `&`, not an escaped name.
fn check_unicode_names(tokens: &[Token]) -> Result<(), Refusal> {
    for w in tokens.windows(3) {
        let [Token::Word(u), Token::Ampersand, name] = w else {
            continue;
        };
        let quoted = match name {
            Token::Word(n) => n.quote_style == Some('"'),
            Token::DoubleQuotedString(_) => true,
            _ => false,
        };
        if u.quote_style.is_none() && u.value.eq_ignore_ascii_case("u") && quoted {
            return Err(Refusal::not_allowed(
                "names with Unicode escapes (U&\"...\") never run: the server checks names by \
                 their text",
                Some("write the name without Unicode escapes"),
            ));
        }
    }
    Ok(())
}

/// The rules on words: `set_config`, `ruum_*`, `public.` / `main.`, and the SQLite file
/// functions.
fn check_names(engine: EngineKind, sig: &[&Token]) -> Result<(), Refusal> {
    let own_schema = match engine {
        EngineKind::Postgres => "public",
        EngineKind::Sqlite => "main",
    };
    for (i, t) in sig.iter().enumerate() {
        let Token::Word(w) = t else { continue };
        let lower = w.value.to_ascii_lowercase();
        if lower == "set_config" {
            return Err(session_statement());
        }
        if lower.starts_with("ruum_") {
            return Err(Refusal::not_allowed(
                "names that start with ruum_ belong to the platform and never run in a statement",
                Some("use the names of the database's own tables, views and columns"),
            ));
        }
        if engine == EngineKind::Sqlite
            && matches!(lower.as_str(), "load_extension" | "readfile" | "writefile")
        {
            return Err(Refusal::not_allowed(
                format!("{lower} never runs"),
                Some("leave the function out"),
            ));
        }
        if lower == own_schema && matches!(sig.get(i + 1), Some(Token::Period)) {
            return Err(Refusal::not_allowed(
                format!(
                    "write the names of the database's tables without the schema ({own_schema}. \
                     is not allowed; the server never rewrites a name)"
                ),
                Some(HINT_UNQUALIFIED_NAMES),
            ));
        }
    }
    Ok(())
}

fn not_allowed_kind() -> Refusal {
    Refusal::not_allowed(
        "this kind of statement never runs through the query API (roles, grants, schemas, \
         databases, extensions, session and file statements)",
        Some("run queries, INSERT, UPDATE, DELETE or schema changes of tables, views and indexes"),
    )
}

/// The statement kinds that run (rule 9).
fn classify(engine: EngineKind, statement: &Statement) -> Result<StatementKind, Refusal> {
    use StatementKind::*;
    Ok(match statement {
        // `SELECT ... INTO` makes a table: a schema change (review Q-1, N-2).
        Statement::Query(q) if query_has_into(q) => SchemaChange,
        // `WITH x AS (UPDATE ...) SELECT ...` and `WITH ... DELETE ...` change rows.
        Statement::Query(q) if !modifying_statements(q).is_empty() => Write,
        Statement::Query(_) => Read,
        Statement::Insert(_)
        | Statement::Update(_)
        | Statement::Delete(_)
        | Statement::Merge(_)
        | Statement::Truncate(_) => Write,
        Statement::Explain {
            statement,
            analyze,
            options,
            ..
        } => {
            // `EXPLAIN (ANALYZE)` and `EXPLAIN (ANALYZE <any value>)` count as ANALYZE (fail
            // closed; review Q-1, N-1).
            let analyze = *analyze
                || options.as_ref().is_some_and(|o| {
                    o.iter()
                        .any(|opt| opt.name.value.eq_ignore_ascii_case("analyze"))
                });
            match classify(engine, statement)? {
                // EXPLAIN without ANALYZE plans the statement but does not run it.
                _ if !analyze => Read,
                kind => kind,
            }
        }
        Statement::CreateTable(_)
        | Statement::CreateView(_)
        | Statement::CreateIndex(_)
        | Statement::CreateVirtualTable { .. }
        | Statement::AlterTable(_)
        | Statement::AlterIndex { .. }
        | Statement::AlterView { .. }
        | Statement::AlterType(_)
        | Statement::CreateFunction(_)
        | Statement::DropFunction(_)
        | Statement::CreateTrigger(_)
        | Statement::DropTrigger(_)
        | Statement::CreateSequence { .. }
        | Statement::CreateType { .. }
        | Statement::CreateDomain(_)
        | Statement::DropDomain(_)
        | Statement::Comment { .. }
        | Statement::RenameTable(_) => SchemaChange,
        Statement::Drop {
            object_type:
                ObjectType::Table
                | ObjectType::View
                | ObjectType::MaterializedView
                | ObjectType::Index
                | ObjectType::Sequence
                | ObjectType::Type,
            ..
        } => SchemaChange,
        Statement::Pragma { name, is_eq, .. } if engine == EngineKind::Sqlite => {
            let allowed = !is_eq
                && name.0.len() == 1
                && name.0[0].as_ident().is_some_and(|i| {
                    SQLITE_PRAGMA_ALLOW_LIST.contains(&i.value.to_ascii_lowercase().as_str())
                });
            if !allowed {
                return Err(Refusal::not_allowed(
                    format!(
                        "only the read-only PRAGMAs run: {}",
                        SQLITE_PRAGMA_ALLOW_LIST.join(", ")
                    ),
                    Some("use one of the read-only PRAGMAs, without a value"),
                ));
            }
            Read
        }
        Statement::StartTransaction { .. }
        | Statement::Commit { .. }
        | Statement::Rollback { .. }
        | Statement::Savepoint { .. }
        | Statement::ReleaseSavepoint { .. } => return Err(transaction_control()),
        Statement::Set(_) => return Err(session_statement()),
        Statement::Reset(_) | Statement::Discard { .. } => return Err(session_statement()),
        _ => return Err(not_allowed_kind()),
    })
}

/// The data-modifying statements of a query: the `INSERT`, `UPDATE`, `DELETE` and `MERGE` of
/// its `WITH` and of its body (also of set operations and nested queries there). Postgres
/// takes them only at the top level of a statement, but the walk takes every one it finds.
pub(super) fn modifying_statements(q: &Query) -> Vec<&Statement> {
    fn in_set<'a>(s: &'a SetExpr, out: &mut Vec<&'a Statement>) {
        match s {
            SetExpr::Insert(st)
            | SetExpr::Update(st)
            | SetExpr::Delete(st)
            | SetExpr::Merge(st) => out.push(st),
            SetExpr::Query(q) => in_query(q, out),
            SetExpr::SetOperation { left, right, .. } => {
                in_set(left, out);
                in_set(right, out);
            }
            _ => {}
        }
    }
    fn in_query<'a>(q: &'a Query, out: &mut Vec<&'a Statement>) {
        if let Some(with) = &q.with {
            for cte in &with.cte_tables {
                in_query(&cte.query, out);
            }
        }
        in_set(&q.body, out);
    }
    let mut out = Vec::new();
    in_query(q, &mut out);
    out
}

/// A name as long as the engine stores it: Postgres cuts it after 63 bytes, at a whole character.
fn stored_length(engine: EngineKind, name: &str) -> &str {
    match engine {
        EngineKind::Postgres => &name[..name.floor_char_boundary(63)],
        EngineKind::Sqlite => name,
    }
}

/// An identifier as the engine stores it: Postgres cuts a long name and folds an unquoted one to
/// lower case (ASCII letters only). The parser made one quote of a doubled one already.
pub fn ident_text(engine: EngineKind, i: &sqlparser::ast::Ident) -> String {
    let name = stored_length(engine, &i.value);
    if engine == EngineKind::Postgres && i.quote_style.is_none() {
        name.to_ascii_lowercase()
    } else {
        name.to_string()
    }
}

/// The parts of a name as one text; a part with a dot or a quote in it is quoted.
fn dotted(parts: &[String]) -> String {
    let parts: Vec<String> = parts.iter().map(|p| super::key_part(p)).collect();
    parts.join(".")
}

/// A target name as the engine stores it, with its schema when the statement gives one.
fn relation_text(engine: EngineKind, name: &ObjectName, is_column: bool) -> Option<String> {
    let mut parts: Vec<String> = name
        .0
        .iter()
        .filter_map(|p| p.as_ident())
        .map(|i| ident_text(engine, i))
        .collect();
    if is_column && parts.len() > 1 {
        parts.pop();
    }
    (!parts.is_empty()).then(|| dotted(&parts))
}

/// The relations of [`Analysis::tables`]: the targets of the catalog rule ([`Targets`]).
fn target_relations(engine: EngineKind, statement: &Statement) -> Vec<String> {
    let mut t = Targets {
        engine: Some(engine),
        ..Targets::default()
    };
    t.statement(statement);
    t.relations
}

/// The catalog rule (rule 10): refuses a statement that writes to a catalog relation or changes
/// a catalog object.
fn check_catalog_targets(engine: EngineKind, statement: &Statement) -> Result<(), Refusal> {
    let mut t = Targets::default();
    t.statement(statement);
    let hit = t.names.iter().any(|n| is_catalog_name(engine, n, false))
        || t.column_names
            .iter()
            .any(|n| is_catalog_name(engine, n, true));
    if hit {
        return Err(Refusal::not_allowed(
            "writes to the system catalog never run (pg_catalog, information_schema and names \
             that start with pg_; on SQLite sqlite_schema); the catalog can be read",
            Some(
                "write to the database's own tables; the platform's options hold the limits of \
                 the call",
            ),
        ));
    }
    Ok(())
}

/// A part of a name that is not a plain name (a function call, an expression): the catalog
/// rule takes it as a catalog name (fail closed).
const ODD_PART: &str = "pg_";

/// The lower-case parts of a name.
fn name_parts(name: &ObjectName) -> Vec<String> {
    name.0
        .iter()
        .map(|p| match p.as_ident() {
            Some(i) => i.value.to_ascii_lowercase(),
            None => ODD_PART.to_string(),
        })
        .collect()
}

/// The names that a statement writes to or changes ([`Targets::statement`]), as lower-case
/// parts.
#[derive(Default)]
struct Targets {
    names: Vec<Vec<String>>,
    /// Names of the form `<table>.<column>` (`COMMENT ON COLUMN`): the last part is a column.
    column_names: Vec<Vec<String>>,
    /// Set by [`target_relations`]: fill `relations`, in the dialect of the engine.
    engine: Option<EngineKind>,
    relations: Vec<String>,
}

impl Targets {
    fn name(&mut self, n: &ObjectName) {
        self.names.push(name_parts(n));
        self.relation(n, false);
    }

    fn relation(&mut self, n: &ObjectName, is_column: bool) {
        if let Some(text) = self.engine.and_then(|e| relation_text(e, n, is_column)) {
            self.shown(text);
        }
    }

    fn shown(&mut self, text: String) {
        if !self.relations.contains(&text) {
            self.relations.push(text);
        }
    }

    fn factor(&mut self, f: &TableFactor) {
        if let TableFactor::Table { name, .. } = f {
            self.name(name);
        }
    }

    /// `a JOIN b ...` of an `UPDATE` or `DELETE`: a multi-table write writes to every one.
    fn joined(&mut self, t: &TableWithJoins) {
        self.factor(&t.relation);
        for j in &t.joins {
            self.factor(&j.relation);
        }
    }

    /// The tables that `SELECT ... INTO` makes.
    fn into(&mut self, s: &SetExpr) {
        match s {
            SetExpr::Select(select) => {
                for target in select.into.iter().flat_map(|i| &i.targets) {
                    if let Some(engine) = self.engine {
                        let parts: Vec<String> = match target {
                            Expr::Identifier(i) => vec![ident_text(engine, i)],
                            Expr::CompoundIdentifier(is) => {
                                is.iter().map(|i| ident_text(engine, i)).collect()
                            }
                            _ => Vec::new(),
                        };
                        if !parts.is_empty() {
                            self.shown(dotted(&parts));
                        }
                    }
                    self.names.push(match target {
                        Expr::Identifier(i) => vec![i.value.to_ascii_lowercase()],
                        Expr::CompoundIdentifier(is) => {
                            is.iter().map(|i| i.value.to_ascii_lowercase()).collect()
                        }
                        _ => vec![ODD_PART.to_string()],
                    });
                }
            }
            SetExpr::Query(q) => self.into(&q.body),
            SetExpr::SetOperation { left, right, .. } => {
                self.into(left);
                self.into(right);
            }
            _ => {}
        }
    }

    /// The write targets of a query: its data-modifying `WITH` parts and `SELECT ... INTO`.
    fn query(&mut self, q: &Query) {
        for s in modifying_statements(q) {
            self.statement(s);
        }
        self.into(&q.body);
    }

    /// Write targets (also of nested data-modifying statements and of `EXPLAIN`) and the
    /// objects of schema changes.
    fn statement(&mut self, statement: &Statement) {
        match statement {
            Statement::Query(q) => self.query(q),
            Statement::Insert(i) => {
                if let TableObject::TableName(n) = &i.table {
                    self.name(n);
                }
                if let Some(source) = &i.source {
                    for s in modifying_statements(source) {
                        self.statement(s);
                    }
                }
            }
            Statement::Update(u) => self.joined(&u.table),
            Statement::Delete(d) => {
                for n in &d.tables {
                    self.name(n);
                }
                match &d.from {
                    FromTable::WithFromKeyword(ts) | FromTable::WithoutKeyword(ts) => {
                        for t in ts {
                            self.joined(t);
                        }
                    }
                }
            }
            Statement::Merge(m) => self.factor(&m.table),
            Statement::Truncate(t) => {
                for target in &t.table_names {
                    self.name(&target.name);
                }
            }
            Statement::Explain { statement, .. } => self.statement(statement),
            // The query of `CREATE TABLE ... AS` and `CREATE VIEW ... AS` can hold a
            // data-modifying `WITH` (backlog 2026-11-09 S-16).
            Statement::CreateTable(c) => {
                self.name(&c.name);
                if let Some(q) = &c.query {
                    self.query(q);
                }
            }
            Statement::CreateView(c) => {
                self.name(&c.name);
                self.query(&c.query);
            }
            Statement::CreateIndex(c) => {
                self.name(&c.table_name);
                if let Some(n) = &c.name {
                    self.names.push(name_parts(n));
                }
            }
            Statement::CreateVirtualTable { name, .. }
            | Statement::AlterIndex { name, .. }
            | Statement::AlterView { name, .. }
            | Statement::CreateSequence { name, .. }
            | Statement::CreateType { name, .. } => self.name(name),
            Statement::AlterTable(a) => self.name(&a.name),
            Statement::AlterType(a) => self.name(&a.name),
            Statement::CreateFunction(f) => self.name(&f.name),
            Statement::DropFunction(f) => {
                for d in &f.func_desc {
                    self.name(&d.name);
                }
            }
            Statement::CreateTrigger(t) => {
                self.name(&t.table_name);
                self.names.push(name_parts(&t.name));
            }
            Statement::DropTrigger(t) => {
                if let Some(n) = &t.table_name {
                    self.name(n);
                }
            }
            Statement::CreateDomain(d) => self.name(&d.name),
            Statement::DropDomain(d) => self.name(&d.name),
            Statement::RenameTable(rs) => {
                for r in rs {
                    self.name(&r.old_name);
                    self.name(&r.new_name);
                }
            }
            Statement::Drop { names, .. } => {
                for n in names {
                    self.name(n);
                }
            }
            Statement::Comment {
                object_type,
                object_name,
                ..
            } => match object_type {
                CommentObject::Column => {
                    self.column_names.push(name_parts(object_name));
                    self.relation(object_name, true);
                }
                _ => self.name(object_name),
            },
            _ => {}
        }
    }
}

/// Whether a name (lower-case parts, in the dialect of `engine`) names a catalog relation or
/// object. `column`: the last part is a column, so the relation is the part before it.
fn is_catalog_name(engine: EngineKind, parts: &[String], column: bool) -> bool {
    let parts = if column && parts.len() > 1 {
        &parts[..parts.len() - 1]
    } else {
        parts
    };
    let Some((relation, schemas)) = parts.split_last() else {
        return false;
    };
    match engine {
        EngineKind::Postgres => {
            if schemas.is_empty() {
                relation.starts_with("pg_")
            } else {
                schemas
                    .iter()
                    .any(|s| s == "pg_catalog" || s == "information_schema" || s.starts_with("pg_"))
            }
        }
        EngineKind::Sqlite => matches!(
            relation.as_str(),
            "sqlite_schema" | "sqlite_master" | "sqlite_temp_schema" | "sqlite_temp_master"
        ),
    }
}

/// Whether a query (or one of its set operations) has `INTO`.
fn query_has_into(q: &Query) -> bool {
    fn set_has_into(s: &SetExpr) -> bool {
        match s {
            SetExpr::Select(select) => select.into.is_some(),
            SetExpr::Query(q) => query_has_into(q),
            SetExpr::SetOperation { left, right, .. } => set_has_into(left) || set_has_into(right),
            _ => false,
        }
    }
    set_has_into(&q.body)
}

/// Whether a token is a literal (a value written into the statement).
///
/// On SQLite a double-quoted word is a literal too: SQLite reads `"Alice"` as a string when no
/// column has that name (the DQS quirk), so the log cannot keep it (review Q-1, R-3). The log
/// then shows a double-quoted name as a marker as well; that loses a name, never a value.
fn is_literal(engine: EngineKind, t: &Token) -> bool {
    if engine == EngineKind::Sqlite
        && let Token::Word(w) = t
        && w.quote_style == Some('"')
    {
        return true;
    }
    matches!(
        t,
        Token::Number(..)
            | Token::SingleQuotedString(_)
            | Token::DoubleQuotedString(_)
            | Token::TripleSingleQuotedString(_)
            | Token::TripleDoubleQuotedString(_)
            | Token::DollarQuotedString(_)
            | Token::SingleQuotedByteStringLiteral(_)
            | Token::DoubleQuotedByteStringLiteral(_)
            | Token::TripleSingleQuotedByteStringLiteral(_)
            | Token::TripleDoubleQuotedByteStringLiteral(_)
            | Token::SingleQuotedRawStringLiteral(_)
            | Token::DoubleQuotedRawStringLiteral(_)
            | Token::TripleSingleQuotedRawStringLiteral(_)
            | Token::TripleDoubleQuotedRawStringLiteral(_)
            | Token::NationalStringLiteral(_)
            | Token::QuoteDelimitedStringLiteral(_)
            | Token::NationalQuoteDelimitedStringLiteral(_)
            | Token::EscapedStringLiteral(_)
            | Token::UnicodeStringLiteral(_)
            | Token::HexStringLiteral(_)
    )
}

/// The normalized statement: every literal token becomes `$L1`, `$L2`, ... in order; comments
/// and runs of whitespace become one space.
///
/// A number directly followed by a word (no whitespace) is one literal: Postgres 16+ reads
/// `0o17` and `0b101` as numbers, while the tokenizer splits them into the number `0` and the
/// words `o17` and `b101` (review Q-1, R-2). Postgres refuses every other such case ("trailing
/// junk after numeric literal"), so the merge hides no name.
fn normalize_tokens(engine: EngineKind, tokens: &[Token]) -> String {
    let mut out = String::new();
    let mut n = 0usize;
    let mut space = false;
    let mut iter = tokens.iter().peekable();
    while let Some(t) = iter.next() {
        match t {
            Token::EOF => {}
            Token::Whitespace(_) => space = true,
            t => {
                if space && !out.is_empty() {
                    out.push(' ');
                }
                space = false;
                if is_literal(engine, t) {
                    n += 1;
                    out.push_str(&format!("$L{n}"));
                    if matches!(t, Token::Number(..)) {
                        while matches!(iter.peek(), Some(Token::Word(_) | Token::Number(..))) {
                            iter.next();
                        }
                    }
                } else {
                    out.push_str(&t.to_string());
                }
            }
        }
    }
    out
}

/// The hint of a refused read of free-form catalog text ([`catalog_text_refusal`]).
pub const HINT_CATALOG_TEXT: &str = "catalog_text_needs_manage";

/// The relations and functions of the Postgres catalog that show free-form text of the
/// database's schema: function bodies, view and rule definitions, defaults, check and index
/// expressions, trigger arguments, policy expressions, comments, the initial values of
/// aggregates, the missing values of added columns, argument defaults, enum labels, and the
/// state of sequences. Such text can
/// hold real values (a token in a default, a name in a comment), and no class covers it.
const CATALOG_TEXT_NAMES: &[&str] = &[
    // Relations and views.
    "pg_aggregate",
    "pg_attrdef",
    "pg_attribute",
    "pg_constraint",
    "pg_description",
    "pg_enum",
    "pg_foreign_server",
    "pg_foreign_table",
    "pg_index",
    "pg_indexes",
    "pg_largeobject",
    "pg_matviews",
    "pg_partitioned_table",
    "pg_policies",
    "pg_policy",
    "pg_proc",
    "pg_rewrite",
    "pg_rules",
    "pg_seclabel",
    "pg_seclabels",
    "pg_sequence",
    "pg_sequences",
    "pg_shdescription",
    "pg_shseclabel",
    "pg_statistic_ext",
    "pg_statistic_ext_data",
    "pg_trigger",
    "pg_type",
    "pg_user_mapping",
    "pg_user_mappings",
    "pg_views",
    // The bounds of a partition: raw values of the partition key (deep review 1, SQL-8). Whole
    // rows of `pg_class` hold them too: `reads_whole_pg_class`.
    "relpartbound",
    // Functions.
    "col_description",
    "enum_first",
    "enum_last",
    "enum_range",
    "obj_description",
    "pg_get_constraintdef",
    "pg_get_expr",
    "pg_get_function_arguments",
    "pg_get_function_sqlbody",
    "pg_get_functiondef",
    "pg_get_indexdef",
    "pg_get_partition_constraintdef",
    "pg_get_partkeydef",
    "pg_get_ruledef",
    "pg_get_statisticsobjdef",
    "pg_get_statisticsobjdef_columns",
    "pg_get_statisticsobjdef_expressions",
    "pg_get_triggerdef",
    "pg_get_viewdef",
    "pg_sequence_last_value",
    "pg_sequence_parameters",
    "shobj_description",
];

/// The names that show the running statements of other callers, with their literals, or end them
/// (deep review 1, SQL-5): every caller of a kind shares one role of the engine, and Postgres
/// shows and lets a role end the sessions of the same role.
const SESSION_NAMES: &[&str] = &[
    "pg_cancel_backend",
    "pg_stat_activity",
    "pg_stat_get_activity",
    "pg_stat_get_backend_activity",
    "pg_terminate_backend",
];

/// The views of `information_schema` that show such text (`column_default`,
/// `routine_definition`, `view_definition`, `check_clause`, `action_statement`, ...).
const INFORMATION_SCHEMA_TEXT: &[&str] = &[
    "attributes",
    "check_constraints",
    "columns",
    "domains",
    "parameters",
    "routines",
    "triggers",
    "views",
];

/// Refuses a Postgres statement that reads free-form text of the catalog (Kimi review of D-3b
/// on `main`, finding 1), for a caller whose role kind is not `owner` or `secret_read` (every
/// agent, and every person without `manage`): the names of [`CATALOG_TEXT_NAMES`] anywhere in
/// the statement, the views of [`INFORMATION_SCHEMA_TEXT`] after `information_schema.`, and
/// `table_to_xml*`, `schema_to_xml*` and `database_to_xml*` (stable built-ins that read a
/// relation, a schema or the database that a string or an OID names, so a name check cannot see
/// what they read). The functions that run a query given as text (`query_to_xml`, `ts_stat`,
/// `ts_rewrite`, `cursor_to_xml`) are volatile, and the engine revokes them from every kind
/// but `owner` (`setup::grants_sql`). Function bodies, defaults, comments and sequence
/// states are text of the schema that no class covers: a default can be a token, a comment a
/// name. Catalog values are not behind the lens (review-Q-2-s21-2 N-1), so these reads would
/// show them as they are. `None` for SQLite, and when the statement names none of them. Like
/// the other rules this is a check of names (a first line): a view of the database's own over
/// the catalog is a relation of `public`, whose columns are masked by their classes.
///
/// Also refused, with the same hint: `EXPLAIN` (deep review 1, SQL-4: a plan prints the constants
/// of the views, policies and defaults that the statement uses, which are the same text), the
/// names of [`SESSION_NAMES`], and whole rows of `pg_class` ([`reads_whole_pg_class`]).
pub fn catalog_text_refusal(engine: EngineKind, sql: &str) -> Option<Refusal> {
    if engine != EngineKind::Postgres {
        return None;
    }
    let dialect = dialect(engine);
    let Ok(tokens) = Tokenizer::new(&*dialect, sql)
        .with_unescape(false)
        .tokenize()
    else {
        return Some(unparsed());
    };
    let sig = significant(&tokens);
    let refusal = |name: &str| {
        Some(Refusal::not_allowed(
            format!(
                "{name} shows free-form text of the database's schema (definitions, defaults, \
                 comments, sequence states), which can hold real values: only a person with \
                 manage on the database reads it"
            ),
            Some(HINT_CATALOG_TEXT),
        ))
    };
    // An empty statement before it (`; explain ...`) is not counted, so skip the semicolons.
    let first = sig.iter().find(|t| !matches!(t, Token::SemiColon));
    if keyword(first).as_deref() == Some("EXPLAIN") {
        return Some(Refusal::not_allowed(
            "EXPLAIN shows the constants of the views, policies and defaults that a statement \
             uses, which can hold real values: only a person with manage on the database runs it",
            Some(HINT_CATALOG_TEXT),
        ));
    }
    if reads_whole_pg_class(&sig) {
        return refusal("a whole row of pg_class");
    }
    for (i, t) in sig.iter().enumerate() {
        let Token::Word(w) = t else { continue };
        let lower = w.value.to_ascii_lowercase();
        if SESSION_NAMES.contains(&lower.as_str()) {
            return Some(Refusal::not_allowed(
                format!(
                    "{lower} shows or ends the statements of other callers: only a person with \
                     manage on the database uses it"
                ),
                Some(HINT_CATALOG_TEXT),
            ));
        }
        let dump = ["table_to_xml", "schema_to_xml", "database_to_xml"]
            .iter()
            .any(|p| lower.starts_with(p));
        if CATALOG_TEXT_NAMES.contains(&lower.as_str()) || dump {
            return refusal(&lower);
        }
        if lower == "information_schema"
            && matches!(sig.get(i + 1), Some(Token::Period))
            && let Some(Token::Word(next)) = sig.get(i + 2)
        {
            let view = next.value.to_ascii_lowercase();
            if INFORMATION_SCHEMA_TEXT.contains(&view.as_str()) {
                return refusal(&format!("information_schema.{view}"));
            }
        }
    }
    None
}

/// Whether a statement that names `pg_class` can read a whole row of it, which holds the raw
/// bounds of a partition (`relpartbound`): a wildcard, `TABLE pg_class`, an alias (or the name
/// itself) used without a column after it, an alias with a column list, a join in parentheses
/// (its alias is a row of all its tables), or the old `*` after the name. A check of tokens that
/// refuses too much rather than too little; `count(*)` and a product of a column are fine.
fn reads_whole_pg_class(sig: &[&Token]) -> bool {
    let word = |i: usize| match sig.get(i) {
        Some(Token::Word(w)) => Some(w.value.to_ascii_lowercase()),
        _ => None,
    };
    let is_period = |i: usize| matches!(sig.get(i), Some(Token::Period));
    // The places of the name, and its aliases with the place where each is declared.
    let mut names: Vec<(String, usize)> = Vec::new();
    for i in 0..sig.len() {
        if word(i).as_deref() != Some("pg_class") || is_period(i + 1) {
            continue;
        }
        // The word before the (qualified) name.
        let start = if i >= 2 && is_period(i - 1) { i - 2 } else { i };
        let before = start.checked_sub(1).and_then(word);
        let in_table_place = matches!(before.as_deref(), Some("from" | "join" | "only"))
            || (start > 0
                && matches!(sig.get(start - 1), Some(Token::Comma))
                && comma_of_from(sig, start - 1));
        if !in_table_place || in_joined_table(sig, start) {
            return true;
        }
        // `pg_class *` (with the children, as without it): Postgres takes an alias after it.
        if matches!(sig.get(i + 1), Some(Token::Mul)) {
            return true;
        }
        let mut at = i + 1;
        if word(at).as_deref() == Some("as") {
            at += 1;
        }
        match keyword(sig.get(at)).as_deref() {
            // No alias: the next clause, or the end.
            Some(
                "WHERE" | "JOIN" | "LEFT" | "RIGHT" | "FULL" | "INNER" | "CROSS" | "NATURAL" | "ON"
                | "USING" | "GROUP" | "ORDER" | "HAVING" | "LIMIT" | "OFFSET" | "FETCH" | "UNION"
                | "INTERSECT" | "EXCEPT" | "WINDOW" | "FOR" | "TABLESAMPLE",
            ) => {}
            _ => {
                if let Some(alias) = word(at) {
                    if matches!(sig.get(at + 1), Some(Token::LParen)) {
                        return true;
                    }
                    names.push((alias, at));
                }
            }
        }
        names.push(("pg_class".to_string(), i));
    }
    if names.is_empty() {
        return false;
    }
    let declared = |i: usize| names.iter().any(|(_, at)| *at == i);
    (0..sig.len()).any(|i| match sig[i] {
        Token::Mul => {
            let count = i >= 2
                && matches!(sig[i - 1], Token::LParen)
                && word(i - 2).as_deref() == Some("count");
            let operand = i >= 1
                && match sig[i - 1] {
                    Token::Word(_) => !matches!(
                        keyword(sig.get(i - 1)).as_deref(),
                        Some("SELECT" | "ALL" | "DISTINCT" | "RETURNING")
                    ),
                    Token::Number(..) | Token::RBracket => true,
                    _ => false,
                }
                // A product goes on after the `*`; a wildcard (`select into r * from ...` of a
                // body) does not.
                && match sig.get(i + 1) {
                    Some(Token::Word(_)) => !matches!(
                        keyword(sig.get(i + 1)).as_deref(),
                        Some(
                            "FROM" | "INTO" | "WHERE" | "GROUP" | "HAVING" | "WINDOW" | "UNION"
                            | "INTERSECT" | "EXCEPT" | "ORDER" | "LIMIT" | "OFFSET" | "FETCH"
                            | "FOR" | "LOOP"
                        )
                    ),
                    None | Some(Token::Comma | Token::RParen | Token::SemiColon) => false,
                    Some(_) => true,
                };
            !count && !operand
        }
        // A column of the same name after a period (`x.c`) is not the row.
        Token::Word(_) => {
            !declared(i)
                && !is_period(i + 1)
                && !(i >= 1 && is_period(i - 1))
                && names.iter().any(|(n, _)| Some(n) == word(i).as_ref())
        }
        _ => false,
    })
}

/// The text of a string or body token as the SQL it can hold: without its quotes, and `''` of a
/// quoted text as one quote. `None` for any other token.
fn text_of(t: &Token) -> Option<String> {
    match t {
        Token::Word(_) => None,
        Token::DollarQuotedString(d) => Some(d.value.clone()),
        other => {
            let shown = other.to_string();
            let (_, body) = shown.split_once('\'')?;
            Some(body.strip_suffix('\'').unwrap_or(body).replace("''", "'"))
        }
    }
}

/// How deep the checks of a migration follow strings in strings.
const TEXT_LEVELS: u8 = 4;

/// Whether a statement of a migration, or the SQL in one of its strings and bodies, has two string
/// constants after each other. Postgres joins them when a line break is between them, so the
/// checks of words would see `'... pg_'` and `'proc ...'` and never the name (Kimi review of
/// SQL-SAFE, round 2). Without a line break it is a syntax error.
fn splits_a_string(engine: EngineKind, sig: &[&Token], depth: u8) -> bool {
    let quoted = |t: &Token| !matches!(t, Token::DollarQuotedString(_)) && text_of(t).is_some();
    if sig.windows(2).any(|w| quoted(w[0]) && quoted(w[1])) {
        return true;
    }
    sig.iter().filter_map(|t| text_of(t)).any(|text| {
        // Text that is no SQL (`it's`): what Postgres accepts between two parts, which is white
        // space with a line break and `--` comments, and never a block comment.
        let looks_split = || {
            // Postgres ends a line at a carriage return too.
            let text = text.replace('\r', "\n");
            let parts: Vec<&str> = text.split('\'').collect();
            parts[1..parts.len() - 1].iter().any(|between| {
                between.contains('\n')
                    && between
                        .lines()
                        .all(|l| l.trim().is_empty() || l.trim_start().starts_with("--"))
            })
        };
        if !text.contains('\'') {
            return false;
        }
        // Too deep to follow: no migration needs a string on this level.
        if depth == 0 {
            return true;
        }
        match Tokenizer::new(&*dialect(engine), &text)
            .with_unescape(false)
            .tokenize()
        {
            Ok(tokens) => splits_a_string(engine, &significant(&tokens), depth - 1),
            Err(_) => looks_split(),
        }
    })
}

/// [`reads_whole_pg_class`] for a statement of a migration, also inside its strings and bodies
/// (`DO $$ ... $$`, `language sql as '...'`), whose text is SQL that the platform does not run
/// itself. A string that only names the table (`'pg_class'::regclass`) reads nothing. A body that
/// the tokenizer does not read, or that lies deeper than [`TEXT_LEVELS`], counts as a read.
fn migration_reads_whole_pg_class(engine: EngineKind, sig: &[&Token], depth: u8) -> bool {
    if reads_whole_pg_class(sig) {
        return true;
    }
    sig.iter().filter_map(|t| text_of(t)).any(|text| {
        let lower = text.to_ascii_lowercase();
        if !lower.contains("pg_class") || matches!(lower.trim(), "pg_class" | "pg_catalog.pg_class")
        {
            return false;
        }
        if depth == 0 {
            return true;
        }
        let Ok(tokens) = Tokenizer::new(&*dialect(engine), &text)
            .with_unescape(false)
            .tokenize()
        else {
            return true;
        };
        tokens
            .split(|t| matches!(t, Token::SemiColon))
            .any(|group| migration_reads_whole_pg_class(engine, &significant(group), depth - 1))
    })
}

/// Whether the table at `table` is part of a join in parentheses, `(a join b on ...)`: the
/// parentheses around it hold no query. An alias after them is a row with the columns of every
/// table inside, under any name.
fn in_joined_table(sig: &[&Token], table: usize) -> bool {
    let mut depth = 0u32;
    for i in (0..table).rev() {
        match sig[i] {
            Token::RParen => depth += 1,
            Token::LParen if depth > 0 => depth -= 1,
            Token::LParen => {
                return !matches!(
                    keyword(sig.get(i + 1)).as_deref(),
                    Some("SELECT" | "WITH" | "INSERT" | "UPDATE" | "DELETE" | "MERGE")
                );
            }
            _ => {}
        }
    }
    false
}

/// Whether the comma at `comma` separates the tables of a `FROM`: going back at the same depth,
/// the first word of a clause is `FROM` or `JOIN`.
fn comma_of_from(sig: &[&Token], comma: usize) -> bool {
    let mut depth = 0u32;
    for i in (0..comma).rev() {
        match sig[i] {
            Token::RParen => depth += 1,
            Token::LParen if depth == 0 => return false,
            Token::LParen => depth -= 1,
            Token::Word(_) if depth == 0 => match keyword(sig.get(i)).as_deref() {
                Some("FROM" | "JOIN") => return true,
                Some("SELECT" | "WHERE" | "BY" | "HAVING" | "VALUES" | "RETURNING" | "SET") => {
                    return false;
                }
                _ => {}
            },
            _ => {}
        }
    }
    false
}

// ------------------------------------------------------------------------- migrations

/// The statement rules of a migration's `up` (card D-2; `applyDatabaseMigration` "Statements
/// that never run in `up`", decisions 0004-35 a, b): `up` holds several statements, and each
/// statement gets the word rules of [`analyze`] that do not need a parse, so a `DO` block or a
/// function body (which the parser cannot read) still runs as the schema owner:
///
/// - transaction control (rule 3, hint `remove_transaction_control`);
/// - `SET` (also `SET LOCAL`, `SET ROLE`), `RESET`, `DISCARD` and `set_config` (rule 4);
/// - role statements: `CREATE`, `ALTER` or `DROP` of a `ROLE`, `USER` or `GROUP`, `GRANT`,
///   `REVOKE`, `ALTER DEFAULT PRIVILEGES`, `REASSIGN OWNED` and `DROP OWNED`;
/// - Unicode-escaped names on Postgres, `ruum_*` names, `public.` / `main.` before a name and
///   the SQLite file functions (rules 5 to 7);
/// - on SQLite, `ATTACH`, `DETACH`, `VACUUM` and `PRAGMA`.
///
/// Every other statement goes to the engine, which runs `up` as the owner of the tables in its
/// own schema: `CREATE SCHEMA` and `CREATE EXTENSION` fail there on the engine rights
/// (decision 0004-35), not here. The text is split into statements by the tokenizer of the
/// engine's dialect, so a `;` inside a string, a quoted name or a dollar-quoted body does not
/// split. Returns the number of statements, or the number (from 1) of the first refused
/// statement with its refusal. An `up` that does not tokenize is refused as statement 0
/// (fail closed); an `up` without a statement is `validation_failed`.
pub fn check_migration(engine: EngineKind, up: &str) -> Result<usize, (usize, Refusal)> {
    let dialect = dialect(engine);
    let tokens = Tokenizer::new(&*dialect, up)
        .with_unescape(false)
        .tokenize()
        .map_err(|_| (0, unparsed()))?;
    let mut n = 0;
    for group in tokens.split(|t| matches!(t, Token::SemiColon)) {
        let sig = significant(group);
        if sig.is_empty() {
            continue;
        }
        n += 1;
        check_migration_statement(engine, group, &sig).map_err(|r| (n, r))?;
    }
    if n == 0 {
        return Err((
            0,
            Refusal::validation("up holds no statement", "/up: send one or more statements"),
        ));
    }
    Ok(n)
}

/// Functions that run a query given as text. The engine revokes them from every role kind but
/// `owner` (`setup::grants_sql`), and a migration runs as the owner, so in `up` they would read
/// what a name check cannot see.
const TEXT_QUERY_FUNCTIONS: &[&str] = &[
    "cursor_to_xml",
    "cursor_to_xmlschema",
    "query_to_xml",
    "query_to_xml_and_xmlschema",
    "query_to_xmlschema",
    "ts_rewrite",
    "ts_stat",
];

/// The catalog-text rule of a migration (Kimi review of D-2 in run 17): [`catalog_text_refusal`]
/// for `up`, for a caller who is not a person with `manage` (every agent, and a person with
/// `edit` on a `masked` or `schema_only` branch). `up` runs as the schema owner, who reads the
/// catalog, and a draft branch keeps the source's function bodies, view definitions, comments and
/// non-secret defaults, which can hold real values; without this rule a migration could copy that
/// text into a column that its author reads plain (a confirmed `normal` column).
///
/// Stricter than the query rule, because `up` runs bodies that the tokenizer does not split
/// (`DO $$ ... $$`, function bodies, string literals): the words of every token are checked,
/// also the words inside a quoted or dollar-quoted string, so `'pg_proc'::regclass` and a DO
/// body that names `pg_attrdef` are refused. Refused: the names of [`CATALOG_TEXT_NAMES`],
/// `information_schema` followed by a view of [`INFORMATION_SCHEMA_TEXT`], the
/// `table_to_xml*`/`schema_to_xml*`/`database_to_xml*` functions, the functions of
/// [`TEXT_QUERY_FUNCTIONS`], the names of [`SESSION_NAMES`], the word `explain` in a string or
/// body (a plan shows the constants of views and policies), and dynamic SQL in a body (`EXECUTE`
/// inside a string or body that is not `EXECUTE FUNCTION` / `EXECUTE PROCEDURE` of a trigger),
/// whose text a check of names cannot see. Like the other rules this is a check of names: a function that the source
/// already had and that runs text as SQL is not seen (backlog D2-8). Escapes that hide a
/// name from a check of words (`U&`, `E'\...'`) are refused. `None` for SQLite. The `usize`
/// is the 1-based number of the statement, as in [`check_migration`].
pub fn migration_catalog_text_refusal(engine: EngineKind, up: &str) -> Option<(usize, Refusal)> {
    if engine != EngineKind::Postgres {
        return None;
    }
    let dialect = dialect(engine);
    let Ok(tokens) = Tokenizer::new(&*dialect, up)
        .with_unescape(false)
        .tokenize()
    else {
        return Some((0, unparsed()));
    };
    let refusal = |what: String| {
        Refusal::not_allowed(
            format!(
                "{what} in up reads free-form text of the database's schema (definitions, \
                 defaults, comments) or runs SQL that the platform cannot check; such text can \
                 hold real values: only a person with manage on the database runs it in a \
                 migration"
            ),
            Some(HINT_CATALOG_TEXT),
        )
    };
    let mut n = 0;
    for group in tokens.split(|t| matches!(t, Token::SemiColon)) {
        let sig = significant(group);
        if sig.is_empty() {
            continue;
        }
        n += 1;
        // A name or string written with escapes is not seen by a check of its words: Postgres
        // reads `U&"\0070g_attrdef"` as `pg_attrdef`, also inside a DO or function body (whose
        // SQL goes to the main parser), and `E'\x70g_proc'::regclass` as `'pg_proc'`. So escapes
        // are refused: top-level `U&"..."` names, and `U&` or a backslash escape string (`E'`)
        // anywhere in a string or body (review of D-2 landing, run 17, 1).
        let unicode_string = group.windows(3).any(|w| {
            matches!(w, [Token::Word(u), Token::Ampersand, t]
                if u.quote_style.is_none()
                    && u.value.eq_ignore_ascii_case("u")
                    && !matches!(t, Token::Word(n) if n.quote_style.is_none()))
        });
        if unicode_string || check_unicode_names(group).is_err() {
            return Some((n, refusal("a Unicode-escaped name or string (U&)".into())));
        }
        for t in &sig {
            if !matches!(t, Token::Word(_))
                && let Some(what) = escape_in_text(&t.to_string())
            {
                return Some((n, refusal(what.into())));
            }
        }
        if splits_a_string(engine, &sig, TEXT_LEVELS) {
            return Some((
                n,
                refusal(
                    "a string in parts (two string constants after each other, which Postgres \
                     joins; write one constant or a dollar-quoted one)"
                        .into(),
                ),
            ));
        }
        // The bounds of a partition in a whole row of `pg_class` (SQL-8), as in a query.
        if migration_reads_whole_pg_class(engine, &sig, TEXT_LEVELS) {
            return Some((n, refusal("a whole row of pg_class".into())));
        }
        // The words of the statement, in order; a word of a string or body is marked.
        let mut words: Vec<(String, bool)> = Vec::new();
        for t in &sig {
            let in_body = !matches!(t, Token::Word(_));
            let text = t.to_string();
            for w in text
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .filter(|w| !w.is_empty())
            {
                words.push((w.to_ascii_lowercase(), in_body));
            }
        }
        for (i, (w, in_body)) in words.iter().enumerate() {
            let next = words.get(i + 1).map(|(n, _)| n.as_str());
            let dump = ["table_to_xml", "schema_to_xml", "database_to_xml"]
                .iter()
                .any(|p| w.starts_with(p));
            // `for r in explain select ...` in a body reads a plan, which holds the constants of
            // the views and policies (SQL-4). A string that holds the word counts too.
            let plan = *in_body && w == "explain";
            if CATALOG_TEXT_NAMES.contains(&w.as_str())
                || SESSION_NAMES.contains(&w.as_str())
                || TEXT_QUERY_FUNCTIONS.contains(&w.as_str())
                || dump
                || plan
            {
                return Some((n, refusal(w.clone())));
            }
            if w == "information_schema"
                && let Some(view) = next
                && INFORMATION_SCHEMA_TEXT.contains(&view)
            {
                return Some((n, refusal(format!("information_schema.{view}"))));
            }
            if *in_body && w == "execute" && !matches!(next, Some("function" | "procedure")) {
                return Some((
                    n,
                    refusal(
                        "dynamic SQL (EXECUTE in a body; a string that holds the word execute \
                         followed by a word other than function or procedure counts too, so \
                         rephrase such a string)"
                            .into(),
                    ),
                ));
            }
        }
    }
    None
}

/// An escape in the text of a string or body token that a check of words cannot read
/// ([`migration_catalog_text_refusal`]): `U&` directly before a quote (a Unicode-escaped name
/// or string, also with `UESCAPE`), or an escape string (`E'`, also `E''` inside a quoted
/// body) that holds a backslash before its closing quote. Fails closed: a literal that only
/// looks like one (rare) is refused too.
fn escape_in_text(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    let b = lower.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$';
    for (i, &c) in b.iter().enumerate() {
        let start = i == 0 || !word(b[i - 1]);
        if c == b'u'
            && start
            && b.get(i + 1) == Some(&b'&')
            && matches!(b.get(i + 2), Some(b'"' | b'\''))
        {
            return Some("a Unicode escape (U&) in a string or body");
        }
        if c == b'e' && start && b.get(i + 1) == Some(&b'\'') {
            let mut j = i + 1;
            while b.get(j) == Some(&b'\'') {
                j += 1;
            }
            while let Some(&d) = b.get(j) {
                if d == b'\'' {
                    break;
                }
                if d == b'\\' {
                    return Some("an escape string (E'...' with a backslash) in a string or body");
                }
                j += 1;
            }
        }
    }
    None
}

/// The word rules of one statement of `up` ([`check_migration`]).
fn check_migration_statement(
    engine: EngineKind,
    tokens: &[Token],
    sig: &[&Token],
) -> Result<(), Refusal> {
    let first = keyword(sig.first());
    let second = keyword(sig.get(1));
    let transaction = match first.as_deref() {
        Some("BEGIN" | "COMMIT" | "END" | "ROLLBACK" | "ABORT" | "SAVEPOINT" | "RELEASE") => true,
        Some("START" | "PREPARE") => second.as_deref() == Some("TRANSACTION"),
        _ => false,
    };
    if transaction {
        return Err(Refusal::not_allowed(
            "transaction control (BEGIN, COMMIT, ROLLBACK, SAVEPOINT, ...) never runs in up: the \
             platform runs up in one transaction that it opens and ends",
            Some(HINT_TRANSACTION_CONTROL),
        ));
    }
    if matches!(first.as_deref(), Some("SET" | "RESET" | "DISCARD")) {
        return Err(Refusal::not_allowed(
            "SET (also SET LOCAL and SET ROLE), RESET, DISCARD and set_config never run in up: \
             the platform sets its own options before each statement",
            Some("leave the option out"),
        ));
    }
    // `ALTER DEFAULT PRIVILEGES` is a grant in another form (it grants future tables to a
    // role, `PUBLIC` too); `REASSIGN OWNED` and `DROP OWNED` change what a role owns or may
    // do (review D-2, 4).
    let role = match first.as_deref() {
        Some("GRANT" | "REVOKE" | "REASSIGN") => true,
        Some("CREATE" | "ALTER" | "DROP") => {
            matches!(second.as_deref(), Some("ROLE" | "USER" | "GROUP"))
                || (first.as_deref() == Some("ALTER") && second.as_deref() == Some("DEFAULT"))
                || (first.as_deref() == Some("DROP") && second.as_deref() == Some("OWNED"))
        }
        _ => false,
    };
    if role {
        return Err(Refusal::not_allowed(
            "role statements (CREATE, ALTER or DROP of a role, GRANT, REVOKE, ALTER DEFAULT \
             PRIVILEGES, REASSIGN OWNED, DROP OWNED) never run in up: the platform keeps the \
             roles and their rights",
            Some("leave the statement out; the platform grants the roles their rights"),
        ));
    }
    if engine == EngineKind::Sqlite
        && matches!(
            first.as_deref(),
            Some("ATTACH" | "DETACH" | "VACUUM" | "PRAGMA")
        )
    {
        return Err(not_allowed_kind());
    }
    if engine == EngineKind::Postgres {
        check_unicode_names(tokens)?;
    }
    check_names(engine, sig)
}

// ------------------------------------------------------------------------- public queries (V-1b)

/// System schemas, metadata views and probing functions that are never allowed in a public
/// database query (card V-1b). Any name starting with `pg_`, `sqlite_` or `ruum_` is also
/// refused, as are `table_to_xml*`, `schema_to_xml*`, `database_to_xml*`, `query_to_xml*` and
/// `cursor_to_xml*`.
pub(super) const PUBLIC_FORBIDDEN_NAMES: &[&str] = &[
    "information_schema",
    "extensions",
    "temp",
    "current_user",
    "session_user",
    "current_role",
    // Postgres 16 and later: the authentication method and identity (review of PUBQ-2). `user`
    // is not here: it is a common column name on SQLite; the AST check refuses the Postgres
    // keyword function `user` (a call without parentheses).
    "system_user",
    "current_schema",
    "current_schemas",
    "current_database",
    "current_catalog",
    "version",
    "current_setting",
    "inet_server_addr",
    "inet_server_port",
    "inet_client_addr",
    "inet_client_port",
    "txid_current",
    "col_description",
    "obj_description",
    "shobj_description",
    "enum_first",
    "enum_last",
    "enum_range",
    "to_regclass",
    "to_regproc",
    "to_regprocedure",
    "to_regoper",
    "to_regoperator",
    "to_regtype",
    "to_regnamespace",
    "to_regrole",
    "to_regcollation",
    "regclass",
    "regproc",
    "regprocedure",
    "regoper",
    "regoperator",
    "regtype",
    "regnamespace",
    "regrole",
    "regconfig",
    "regdictionary",
    "has_table_privilege",
    "has_schema_privilege",
    "has_column_privilege",
    "has_database_privilege",
    "has_function_privilege",
    "has_sequence_privilege",
    "has_any_column_privilege",
    "has_type_privilege",
    "ts_stat",
    "ts_rewrite",
];

pub(super) const PUBLIC_XML_PREFIXES: &[&str] = &[
    "table_to_xml",
    "schema_to_xml",
    "database_to_xml",
    "query_to_xml",
    "cursor_to_xml",
];

/// Checks the stricter rules of a public database query (card V-1b, design 9.9), on a thread
/// with [`PARSE_STACK_BYTES`]:
///
/// - Only a read-only `Statement::Query` runs (no `EXPLAIN`, no `PRAGMA`, no DML/DDL).
/// - No system catalog, `pg_*`, `sqlite_*`, `ruum_*`, metadata probing functions or `LATERAL`.
/// - Every table or view referenced anywhere in the query (including subqueries and CTEs) must
///   be an unqualified name either declared as a CTE or explicitly listed in `allowed_tables`.
/// - No table-valued functions in `FROM`/`JOIN`.
pub fn check_public_query(
    engine: EngineKind,
    sql: &str,
    allowed_tables: &std::collections::HashSet<String>,
) -> Result<(), Refusal> {
    let sql = sql.to_string();
    let allowed = allowed_tables.clone();
    let run = move || check_public_query_here(engine, &sql, &allowed);
    match std::thread::Builder::new()
        .name("ruum-sql-public".into())
        .stack_size(PARSE_STACK_BYTES)
        .spawn(run)
        .map(|h| h.join())
    {
        Ok(Ok(res)) => res,
        _ => Err(unparsed()),
    }
}

/// The longest identifier Postgres keeps (NAMEDATALEN - 1); a longer one is cut to this length.
const PG_MAX_IDENTIFIER_BYTES: usize = 63;

/// The length in bytes of the name a word token stands for. The tokens are not unescaped, so a
/// doubled quote inside a quoted name counts once.
fn identifier_bytes(w: &sqlparser::tokenizer::Word) -> usize {
    match w.quote_style {
        Some(q) => {
            let doubled: String = [q, q].iter().collect();
            w.value.len() - w.value.matches(doubled.as_str()).count() * q.len_utf8()
        }
        None => w.value.len(),
    }
}

fn check_public_query_here(
    engine: EngineKind,
    sql: &str,
    allowed_tables: &std::collections::HashSet<String>,
) -> Result<(), Refusal> {
    let dialect = dialect(engine);
    let tokens = Tokenizer::new(&*dialect, sql)
        .with_unescape(false)
        .tokenize()
        .map_err(|_| unparsed())?;
    let sig = significant(&tokens);
    let parsed = parse_sql(engine, sql)?;
    let [statement] = parsed.as_slice() else {
        return Err(Refusal::validation(
            "send one statement per call",
            "/sql: send one SQL statement",
        ));
    };

    let Statement::Query(query) = statement else {
        return Err(Refusal::not_allowed(
            "only read-only SELECT queries run on a public database (EXPLAIN and PRAGMA are not \
             allowed)",
            Some(HINT_PUBLIC_QUERY_NOT_ALLOWED),
        ));
    };
    if query_has_into(query) || !modifying_statements(query).is_empty() {
        return Err(Refusal::not_allowed(
            "a public database query is read-only",
            Some(HINT_PUBLIC_QUERY_NOT_ALLOWED),
        ));
    }

    // Refuse catalog/system names, metadata probing functions, `LATERAL` and 3-part names.
    for (i, t) in sig.iter().enumerate() {
        let Token::Word(w) = t else { continue };
        // Final Kimi review of V-1b: Postgres cuts every identifier to 63 bytes
        // (NAMEDATALEN - 1), quoted or not, aliases included. The checks here compare whole
        // names, so a 64-byte alias would name a hidden 63-byte column in the database
        // (`group by "<63-byte personal column>x"`). No Postgres object has a longer name, so
        // a longer word is refused.
        if engine == EngineKind::Postgres && identifier_bytes(w) > PG_MAX_IDENTIFIER_BYTES {
            return Err(Refusal::not_allowed(
                format!(
                    "a name in a public database query is at most {PG_MAX_IDENTIFIER_BYTES} \
                     bytes long"
                ),
                Some(HINT_PUBLIC_QUERY_NOT_ALLOWED),
            ));
        }
        let lower = w.value.to_ascii_lowercase();
        // Kimi review of V-1b, finding 4: an unquoted name outside ASCII may fold differently in
        // the database than here (`Ä` against a quoted table `"Ä"` and a private `ä`). Quoted
        // names compare exactly and stay allowed.
        if w.quote_style.is_none() && !w.value.is_ascii() {
            return Err(Refusal::not_allowed(
                "quote a name outside ASCII in a public database query",
                Some(HINT_PUBLIC_QUERY_NOT_ALLOWED),
            ));
        }
        // Kimi review of V-1b, finding 1: CTE names are scoped (a later, nested or self
        // reference can reach the real table of the same name), so a public query takes no
        // `WITH`; a derived table does the same job. `WITH TIME ZONE` in a type stays allowed.
        if w.quote_style.is_none()
            && (lower == "recursive"
                || (lower == "with"
                    && !matches!(
                        sig.get(i + 1),
                        Some(Token::Word(n))
                            if n.quote_style.is_none() && n.value.eq_ignore_ascii_case("time")
                    )))
        {
            return Err(Refusal::not_allowed(
                "WITH is not allowed in a public database query; use a subquery in FROM",
                Some(HINT_PUBLIC_QUERY_NOT_ALLOWED),
            ));
        }
        // Kimi re-check 5 of V-1b: `ROLLUP(1)`, `CUBE(1)` and `GROUPING SETS` take select-list
        // ordinals inside parentheses.
        if w.quote_style.is_none() && matches!(lower.as_str(), "rollup" | "cube" | "grouping") {
            return Err(Refusal::not_allowed(
                "ROLLUP, CUBE and GROUPING SETS are not allowed in a public database query",
                Some(HINT_PUBLIC_QUERY_NOT_ALLOWED),
            ));
        }
        // Kimi review of V-1b, finding 3: a natural join compares columns that the query never
        // names, so the hidden-column check cannot see them.
        if w.quote_style.is_none() && lower == "natural" {
            return Err(Refusal::not_allowed(
                "NATURAL JOIN is not allowed in a public database query; name the join columns",
                Some(HINT_PUBLIC_QUERY_NOT_ALLOWED),
            ));
        }
        if w.quote_style.is_none() && lower == "lateral" {
            return Err(Refusal::not_allowed(
                "LATERAL is not allowed in a public database query",
                Some(HINT_PUBLIC_QUERY_NOT_ALLOWED),
            ));
        }
        if lower.starts_with("pg_")
            || lower.starts_with("sqlite_")
            || lower.starts_with("ruum_")
            || PUBLIC_FORBIDDEN_NAMES.contains(&lower.as_str())
            || PUBLIC_XML_PREFIXES.iter().any(|p| lower.starts_with(p))
        {
            return Err(Refusal::not_allowed(
                "system catalogs and metadata functions are not visible on a public database",
                Some(HINT_PUBLIC_QUERY_NOT_ALLOWED),
            ));
        }
        // Refuse 3-part qualified names (`a.b.c`).
        if matches!(sig.get(i + 1), Some(Token::Period))
            && matches!(sig.get(i + 3), Some(Token::Period))
        {
            return Err(Refusal::not_allowed(
                "schema-qualified names are not allowed on a public database",
                Some(HINT_TABLE_NOT_IN_PUBLIC_SCHEMA),
            ));
        }
    }

    // Parser-based (AST) public SQL allow-list check (card PUBQ-2, backlog T-249): walks every
    // clause, subquery, join, function and expression in `sqlparser`'s AST for both Postgres and
    // SQLite, failing closed on any unhandled construct.
    super::public_ast::check_public_statement(engine, statement, allowed_tables)
}

#[cfg(test)]
mod migration_tests {
    use super::*;

    /// Kimi review of D-2 in run 17: a migration of a caller without manage cannot read the
    /// catalog's free-form text, also not from a DO body, a string or dynamic SQL.
    #[test]
    fn migrations_of_callers_without_manage_read_no_catalog_text() {
        let pg = EngineKind::Postgres;
        let refused = |up: &str| {
            let (n, r) = migration_catalog_text_refusal(pg, up)
                .unwrap_or_else(|| panic!("{up:?} was allowed"));
            assert_eq!(r.hint.as_deref(), Some(HINT_CATALOG_TEXT), "{up}");
            n
        };
        assert_eq!(
            refused(
                "create table sink (v text); insert into sink(v) select pg_get_expr(adbin, adrelid) \
                 from pg_catalog.pg_attrdef"
            ),
            2
        );
        refused("insert into sink select prosrc from PG_PROC");
        refused("insert into sink select prosrc from \"pg_proc\"");
        refused("do $$ begin insert into sink select prosrc from pg_proc; end $$");
        refused("do $b$ begin insert into sink select d from pg_description; end $b$");
        refused("insert into sink select relname from pg_class where oid = 'pg_rewrite'::regclass");
        refused("do $$ begin execute 'insert into sink select prosrc from pg_' || 'proc'; end $$");
        refused("do $$ begin EXECUTE format('select %s', 1); end $$");
        refused(
            "create function f() returns setof text language plpgsql as $$ begin return query \
             execute 'select 1'; end $$",
        );
        refused("insert into sink select query_to_xml('select 1', true, true, '')::text");
        refused("insert into sink select table_to_xml('people', true, true, '')::text");
        refused("insert into sink select column_default from information_schema.columns");
        refused("do $$ begin perform 1 from information_schema.routines; end $$");
        // A plan and the statements of other sessions (deep review 1, SQL-4 and SQL-5).
        refused(
            "do $$ declare r record; begin for r in explain (verbose) select * from vip loop \
             insert into sink values (r.\"QUERY PLAN\"); end loop; end $$",
        );
        refused("insert into sink select query from pg_stat_activity");
        refused("insert into sink select relpartbound::text from pg_class");
        // Whole rows of `pg_class` hold the bounds too (Kimi review, round 1).
        for up in [
            "insert into sink select c::text from pg_class c",
            "create table sink2 as select * from pg_class",
            "do $$ begin insert into sink select c::text from pg_class c; end $$",
            // A join in parentheses, the old `*` and a wildcard after a target (review, 1).
            "insert into sink select j::text from (pg_namespace n join pg_class c on true) j",
            "do $$ begin insert into sink select j::text from (pg_namespace n join pg_class c \
             on c.relnamespace = n.oid) j; end $$",
            "create function f() returns setof text language sql as 'select j::text from \
             (pg_namespace n join pg_class c on true) j'",
            "insert into sink select c::text from pg_class * c",
            "do $$ begin insert into sink select c::text from pg_class * c; end $$",
            "create function f() returns setof text language sql as 'select c::text from \
             pg_catalog.pg_class * as c'",
            "do $$ declare r record; begin select into r * from pg_class; end $$",
            "do $$ declare r record; begin select into strict r *, 1 from pg_class; end $$",
            "do $$ declare r pg_class; begin null; end $$",
            "do $$ declare r pg_class%rowtype; begin null; end $$",
            "do 'begin insert into sink select row_to_json(c) from pg_catalog.pg_class c; end'",
            "create function f() returns setof text language sql as 'select c::text from pg_class c \
             where relname <> ''x'''",
            "do $a$ begin create function f() returns setof text language sql as \
             $b$ select c::text from pg_class c $b$; end $a$",
            // Postgres joins the parts of a string (Kimi review, round 2).
            "do 'begin insert into sink select c::text from pg_'\n'class c; end'",
            "do 'begin insert into sink select prosrc from pg_' -- a comment\n  'proc; end'",
            "create function f() returns setof text language sql as 'select prosrc from pg_'\n\n'proc'",
            "do $$ begin create function f() returns setof text language sql as \
             'select prosrc from pg_'\n'proc'; end $$",
            "do 'begin create function f() returns setof text language sql as \
             ''select prosrc from pg_''\n''proc''; end'",
            // Strings on the fifth level are not followed (Kimi review, round 3).
            "do $a$ $b$ $c$ $d$ $e$ select 'x' $e$ $d$ $c$ $b$ $a$",
        ] {
            refused(up);
        }
        // Escaped names and strings (review of D-2 landing, run 17, 1).
        refused(
            "do $$ begin insert into sink(id, v) select 1, U&\"\\0070g_get_expr\"(adbin, adrelid) \
             from U&\"\\0070g_attrdef\"; end $$",
        );
        refused("do $$ begin insert into sink select 1 from u&\"\\0070g_attrdef\"; end $$");
        refused(
            "create function f() returns setof text language sql as 'select prosrc from \
             U&\"\\0070g_proc\"'",
        );
        refused("do $$ begin perform 1 from U&\"!0070g_attrdef\" UESCAPE '!'; end $$");
        refused("insert into sink select 1 from U&\"\\0070g_attrdef\"");
        refused(
            "insert into sink select relname from pg_class where oid = U&'\\0070g_rewrite'::regclass",
        );
        refused(
            "insert into sink select relname from pg_class where oid = E'\\x70g_rewrite'::regclass",
        );
        refused(
            "create function f() returns setof oid language sql as 'select E''\\x70g_proc''::regclass::oid'",
        );
        // Allowed: plain DDL and DML, DO blocks without catalog text or dynamic SQL, triggers,
        // and catalog reads that show no free-form text.
        for up in [
            "create table beds (id int primary key, name text default 'x')",
            "do $$ begin update people set email = 'moved-' || email where id = 302; end $$",
            "create trigger t before insert on beds for each row execute function f()",
            "create trigger t before insert on beds for each row execute procedure f()",
            "create function f() returns trigger language plpgsql as $$ begin return new; end $$",
            "insert into beds select 1, relname from pg_class limit 1",
            "do $$ begin if not exists (select 1 from pg_class c where c.relname = 'beds') then \
             insert into log values (1); end if; end $$",
            "insert into beds select 1, 'x' where 'pg_class'::regclass is not null",
            "insert into beds values (5, 'it''s'), (6, '\n'), (7, 'a line\nand it''s next\n')",
            "insert into beds values\n  (8, 'a'),\n  (9,\n'b',\n'c'), (10, '''quoted''')",
            "do $$ begin update beds set name = replace(name, '\n', ' ') || '\n' where name <> ''; end $$",
            "insert into beds select 1, table_name from information_schema.tables limit 1",
            "-- pg_proc in a comment\ncreate table c (id int)",
            "insert into beds values (1, E'no escape here'), (2, 'menu & \"more\"'), (3, 'e')",
            "create table e (id int); insert into beds values (4, 'a\\b')",
        ] {
            assert!(migration_catalog_text_refusal(pg, up).is_none(), "{up}");
        }
        assert!(
            migration_catalog_text_refusal(EngineKind::Sqlite, "select * from pg_proc").is_none()
        );
    }

    fn refused_at(engine: EngineKind, up: &str) -> (usize, Refusal) {
        match check_migration(engine, up) {
            Ok(n) => panic!("{engine:?}: {up:?} was allowed ({n} statements)"),
            Err(e) => e,
        }
    }

    #[test]
    fn up_runs_ddl_dml_do_blocks_and_schema_statements() {
        let pg = EngineKind::Postgres;
        assert_eq!(
            check_migration(
                pg,
                "create table beds (id integer primary key);\n\
                 insert into beds values (1);\n\
                 do $$ begin insert into beds values (2); end $$;\n\
                 create function f() returns int language sql as $$ select 1; $$;"
            ),
            Ok(4)
        );
        // The engine refuses these on its rights (decision 0004-35), not the rules.
        assert_eq!(check_migration(pg, "create schema s"), Ok(1));
        assert_eq!(check_migration(pg, "create extension hstore"), Ok(1));
        assert_eq!(
            check_migration(EngineKind::Sqlite, "create table t (id integer); "),
            Ok(1)
        );
        // A `;` in a literal does not split.
        assert_eq!(
            check_migration(pg, "insert into t values ('a;begin')"),
            Ok(1)
        );
    }

    #[test]
    fn up_refuses_transaction_control_session_and_role_statements_by_number() {
        for e in [EngineKind::Postgres, EngineKind::Sqlite] {
            let (n, r) = refused_at(e, "begin;\ncreate table b (id int);\ncommit;");
            assert_eq!(n, 1);
            assert_eq!(r.hint.as_deref(), Some(HINT_TRANSACTION_CONTROL));
            let (n, r) = refused_at(e, "create table b (id int);\ncommit;");
            assert_eq!(n, 2);
            assert_eq!(r.hint.as_deref(), Some(HINT_TRANSACTION_CONTROL));
            for up in [
                "create table b (id int); set local statement_timeout = 0",
                "create table b (id int); SET statement_timeout = 0",
                "create table b (id int); reset all",
                "create table b (id int); select set_config('a', 'b', true)",
            ] {
                let (n, r) = refused_at(e, up);
                assert_eq!(n, 2, "{up}");
                assert_eq!(r.code, RefusalCode::StatementNotAllowed, "{up}");
            }
            for up in [
                "create role r",
                "grant select on t to public",
                "revoke all on t from public",
                "alter default privileges grant select on tables to public",
                "ALTER DEFAULT PRIVILEGES IN SCHEMA s GRANT ALL ON TABLES TO PUBLIC",
                "reassign owned by current_user to public",
                "drop owned by current_user",
            ] {
                assert_eq!(refused_at(e, up).0, 1, "{up}");
            }
            assert_eq!(refused_at(e, "select * from ruum_mask.k").0, 1);
            assert_eq!(
                refused_at(e, "  ;  -- nothing\n").1.code,
                RefusalCode::ValidationFailed
            );
        }
        let (_, r) = refused_at(EngineKind::Postgres, "create table public.beds (id int)");
        assert_eq!(r.hint.as_deref(), Some(HINT_UNQUALIFIED_NAMES));
        let (_, r) = refused_at(EngineKind::Sqlite, "create table main.beds (id int)");
        assert_eq!(r.hint.as_deref(), Some(HINT_UNQUALIFIED_NAMES));
        assert_eq!(refused_at(EngineKind::Sqlite, "attach 'x' as y").0, 1);
        assert_eq!(
            refused_at(EngineKind::Postgres, "create table U&\"b\" (id int)").0,
            1
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Kimi review of D-3b on `main`, finding 1: the catalog's free-form text is refused for
    /// callers without `manage`; the other catalog reads and plain statements are not.
    #[test]
    fn free_form_catalog_text_is_found() {
        for text in [
            "select prosrc from pg_proc",
            "select p.prosrc from pg_catalog.pg_proc p",
            "select pg_get_functiondef('f'::regproc)",
            "select pg_get_viewdef('v')",
            "select pg_get_expr(adbin, adrelid) from pg_attrdef",
            "select description from pg_description",
            "select obj_description('people'::regclass, 'pg_class')",
            "select col_description('people'::regclass, 1)",
            "select pg_get_constraintdef(oid) from pg_catalog.\"pg_constraint\"",
            "select last_value from pg_sequences",
            "select pg_sequence_last_value('s')",
            "select attmissingval from pg_attribute",
            "select typdefault from pg_type",
            "select enumlabel from pg_enum",
            "select enum_range(null::mood)",
            "select pg_get_function_arguments('f'::regproc)",
            "select definition from pg_views",
            "select column_default from information_schema.columns",
            "select routine_definition from INFORMATION_SCHEMA.Routines",
            "select view_definition from information_schema . views",
            "select schema_to_xml('pg_catalog', true, false, '')",
            "select database_to_xmlschema(true, false, '')",
            "select table_to_xml('pg_catalog.pg_proc'::regclass, true, false, '')",
            // Deep review 1, SQL-4: a plan holds the constants of views, policies and defaults.
            "explain select * from vip",
            "EXPLAIN (verbose, costs off) select * from vip",
            "/* x */ explain analyze select * from vip",
            "; explain select * from vip",
            ";;/* x */ explain select * from vip;",
            "explain (verbose) insert into plants (id) values (1)",
            // SQL-5: the statements and the sessions of other callers.
            "select query from pg_stat_activity",
            "select pg_terminate_backend(pid) from pg_catalog.pg_stat_get_activity(null)",
            "select pg_cancel_backend(1)",
            // SQL-8: the bounds of a partition, also in a whole row of `pg_class`.
            "select relname, relpartbound::text from pg_class where relispartition",
            "select c.\"relpartbound\" from pg_class c",
            "select * from pg_class",
            "select distinct * from pg_catalog.pg_class",
            "select 1, * from pg_class",
            "select c.* from pg_class c",
            "select c from pg_class c",
            "select c::text from pg_catalog.pg_class as c where c.relispartition",
            "select row_to_json(c) from pg_namespace n join pg_class c on c.relnamespace = n.oid",
            "select pg_class from pg_class",
            "select 1, pg_class from pg_class",
            "select (pg_class) from pg_class",
            "select x.c from (select c from pg_class c) x",
            "select z from pg_class c(a, b, z)",
            "table pg_class",
            // A join in parentheses, whose alias is a row of all its tables (review, 1).
            "select j::text from (pg_namespace n join pg_class c on c.relnamespace = n.oid) j",
            "select j from (pg_namespace n join pg_catalog.pg_class c on true) as j",
            "select z from (pg_namespace n cross join pg_class c) j(a, b, z)",
            "select j from ((select 1 as x) s join pg_class c on true) j",
            "select j from (pg_namespace n join (pg_am a join only pg_class c on true) on true) j",
            "select j from pg_am a join (pg_namespace n natural join pg_class) j on true",
            // The old `*` after a table name, and a wildcard after `returning`.
            "select c::text from pg_class * c",
            "select c::text from pg_catalog.pg_class * as c",
            "update plants set name = 'x' from pg_class c where c.oid = 1 returning *",
            "update plants set name = 'x' from pg_class c where c.oid = 1 returning plants.id, *",
        ] {
            let r =
                catalog_text_refusal(PG, text).unwrap_or_else(|| panic!("{text:?} was not found"));
            assert_eq!(r.code, RefusalCode::StatementNotAllowed, "{text}");
            assert_eq!(r.hint.as_deref(), Some(HINT_CATALOG_TEXT), "{text}");
        }
        for text in [
            "select count(*) from plants",
            "select relname from pg_class where relname = 'people'",
            "select count(*) from pg_class",
            "select c.relname, c.relpages * 8 from pg_catalog.pg_class c where c.relkind = 'r'",
            "select n.nspname, c.relname from pg_namespace n, pg_class as c \
             where c.relnamespace = n.oid order by c.relname",
            "select relname from pg_class order by relname limit 5",
            "select x.relname from (select c.relname from pg_am a join pg_class c on true) x",
            "with x as (select relname from pg_class) select count(*) from x",
            "select id from plants where name in (select relname from pg_namespace, pg_class)",
            "select c.relpages * 8 * c.reltuples, relpages * $1, relpages * (2) from pg_class c",
            "select 'explain' as word",
            "select count(*) from pg_stats where tablename = 'people'",
            "select table_name from information_schema.tables",
            "select * from columns",
            "select 'pg_proc' as name",
            "select setting from pg_settings where name = 'work_mem'",
            // Volatile: the engine revokes it from every kind but owner.
            "select query_to_xml('select 1', true, false, '')",
        ] {
            assert_eq!(catalog_text_refusal(PG, text), None, "{text}");
        }
        assert_eq!(catalog_text_refusal(LITE, "select * from pg_proc"), None);
    }

    const PG: EngineKind = EngineKind::Postgres;
    const LITE: EngineKind = EngineKind::Sqlite;
    const BOTH: [EngineKind; 2] = [PG, LITE];

    fn kind(engine: EngineKind, sql: &str) -> StatementKind {
        match analyze(engine, sql).verdict {
            Ok(k) => k,
            Err(r) => panic!("{engine:?}: {sql:?} was refused: {r:?}"),
        }
    }

    fn refused(engine: EngineKind, sql: &str) -> Refusal {
        match analyze(engine, sql).verdict {
            Ok(k) => panic!("{engine:?}: {sql:?} was allowed as {k:?}"),
            Err(r) => r,
        }
    }

    fn not_allowed(engine: EngineKind, sql: &str) -> Refusal {
        let r = refused(engine, sql);
        assert_eq!(
            r.code,
            RefusalCode::StatementNotAllowed,
            "{engine:?}: {sql:?}: {r:?}"
        );
        r
    }

    #[test]
    fn plain_statements_run() {
        for e in BOTH {
            assert_eq!(kind(e, "select count(*) from plants"), StatementKind::Read);
            assert_eq!(kind(e, "select 1;"), StatementKind::Read);
            assert_eq!(
                kind(e, "with x as (select id from plants) select * from x"),
                StatementKind::Read
            );
            assert_eq!(
                kind(e, "insert into plants (id) values (1)"),
                StatementKind::Write
            );
            assert_eq!(
                kind(e, "update plants set name = 'x' where id = 1"),
                StatementKind::Write
            );
            assert_eq!(kind(e, "delete from plants"), StatementKind::Write);
            assert_eq!(
                kind(e, "create table beds (id integer primary key)"),
                StatementKind::SchemaChange
            );
            assert_eq!(
                kind(e, "alter table plants add column notes text"),
                StatementKind::SchemaChange
            );
            assert_eq!(kind(e, "drop table beds"), StatementKind::SchemaChange);
            assert_eq!(
                kind(e, "create index plants_name on plants (name)"),
                StatementKind::SchemaChange
            );
            assert_eq!(kind(e, "explain select * from plants"), StatementKind::Read);
        }
        assert_eq!(
            kind(PG, "alter table plants alter column id type bigint"),
            StatementKind::SchemaChange
        );
        assert_eq!(kind(PG, "truncate plants"), StatementKind::Write);
        assert_eq!(
            kind(PG, "select * from pg_catalog.pg_tables"),
            StatementKind::Read
        );
        assert_eq!(
            kind(PG, "select table_name from information_schema.tables"),
            StatementKind::Read
        );
        assert_eq!(
            kind(PG, "select extensions.st_astext(geom) from places"),
            StatementKind::Read
        );
        assert_eq!(
            kind(PG, "select * from plants where id = $1"),
            StatementKind::Read
        );
        assert_eq!(
            kind(LITE, "select * from plants where id = ?1"),
            StatementKind::Read
        );
    }

    #[test]
    fn exactly_one_statement() {
        for e in BOTH {
            let r = refused(e, "select 1; select 2");
            assert_eq!(r.code, RefusalCode::ValidationFailed);
            assert!(r.message.contains('2'), "{r:?}");
            let r = refused(e, "select 1; delete from plants");
            assert_eq!(r.code, RefusalCode::ValidationFailed);
            for empty in ["", "   ", ";", "-- nothing"] {
                assert_eq!(refused(e, empty).code, RefusalCode::ValidationFailed);
            }
        }
        // Also when the parse fails: the semicolons count.
        let r = refused(PG, "do $$ begin end $$; select 1");
        assert_eq!(r.code, RefusalCode::ValidationFailed);
    }

    #[test]
    fn transaction_control_never_runs() {
        for e in BOTH {
            for sql in [
                "begin",
                "BEGIN TRANSACTION",
                "start transaction",
                "commit",
                "end",
                "rollback",
                "abort",
                "savepoint a",
                "release savepoint a",
                "rollback to savepoint a",
                "prepare transaction 'x'",
                "commit prepared 'x'",
                "rollback prepared 'x'",
            ] {
                let r = not_allowed(e, sql);
                assert_eq!(
                    r.hint.as_deref(),
                    Some(HINT_TRANSACTION_CONTROL),
                    "{e:?}: {sql}"
                );
            }
        }
    }

    #[test]
    fn session_statements_never_run() {
        for e in BOTH {
            for sql in [
                "set statement_timeout = 0",
                "set local statement_timeout = 0",
                "SET LOCAL work_mem = '1GB'",
                "set role r_0123456789abcdef",
                "set session authorization r_0123456789abcdef",
                "reset role",
                "reset all",
                "reset statement_timeout",
                "discard all",
                "select set_config('role', 'x', false)",
                "select set_config('statement_timeout', '0', true)",
                "select pg_catalog.set_config('search_path', 'public', true)",
                "select * from plants where set_config('x', 'y', true) is not null",
            ] {
                let r = not_allowed(e, sql);
                assert_ne!(r.hint.as_deref(), Some(HINT_TRANSACTION_CONTROL));
            }
        }
    }

    #[test]
    fn role_and_platform_statements_never_run() {
        for e in BOTH {
            for sql in [
                "create role x",
                "alter role current_user set search_path = public",
                "drop role x",
                "create user x",
                "grant r_0123456789abcdef to current_user",
                "grant select on plants to x",
                "revoke select on plants from x",
                "create schema x",
                "drop schema x",
                "create database x",
                "drop database x",
                "create extension pgcrypto",
                "copy plants to stdout",
                "call p()",
                "listen x",
                "vacuum",
            ] {
                not_allowed(e, sql);
            }
        }
    }

    #[test]
    fn do_blocks_never_run() {
        // Postgres: a DO block does not parse, so it is refused (fail closed).
        not_allowed(PG, "do $$ begin perform 1; end $$");
        not_allowed(
            PG,
            "do $$ begin perform set_config('role', 'x', false); end $$",
        );
    }

    #[test]
    fn ruum_names_never_run() {
        for e in BOTH {
            for sql in [
                "select * from ruum_mask.key",
                "select * from ruum_masked.plants",
                "select * from ruum_nosecret.plants",
                "select ruum_pseudonym(name) from plants",
                "select * from ruum_roles",
                "select * from \"ruum_meta\".databases",
            ] {
                not_allowed(e, sql);
            }
        }
    }

    /// Review Q-1, R-1: Postgres reads `U&"set\005fconfig"` as `set_config`.
    #[test]
    fn unicode_escaped_names_never_run() {
        for sql in [
            r#"select U&"set\005fconfig"('statement_timeout', '0', false)"#,
            r#"select u&"set\005fconfig"('work_mem', '7MB', true)"#,
            r#"select U&"set!005fconfig" UESCAPE '!' ('work_mem', '7MB', true)"#,
            r#"select * from U&"\0070ublic".plants"#,
            r#"select * from U&"\0072uum_meta".databases"#,
            r#"select * from U&"plants""#,
            r#"select U&"name" from plants"#,
        ] {
            let r = not_allowed(PG, sql);
            assert_eq!(
                r.hint.as_deref(),
                Some("write the name without Unicode escapes"),
                "{sql}"
            );
        }
        // A Unicode string literal is a value, not a name.
        assert_eq!(kind(PG, r"select U&'d\0061t\+000061'"), StatementKind::Read);
        // With whitespace, `u` is a column and `&` the bitwise and.
        assert_eq!(
            kind(PG, r#"select u & "id" from plants"#),
            StatementKind::Read
        );
    }

    /// Review Q-1, N-1 and N-2.
    #[test]
    fn explain_options_and_select_into_are_classified_by_what_they_do() {
        assert_eq!(
            kind(PG, "explain (analyze) delete from plants"),
            StatementKind::Write
        );
        assert_eq!(
            kind(PG, "explain (analyze true) delete from plants"),
            StatementKind::Write
        );
        assert_eq!(
            kind(PG, "explain (verbose) delete from plants"),
            StatementKind::Read
        );
        assert_eq!(
            kind(PG, "select * into plants2 from plants"),
            StatementKind::SchemaChange
        );
        assert_eq!(
            kind(
                PG,
                "select id into plants3 from plants union select id from plants"
            ),
            StatementKind::SchemaChange
        );
    }

    #[test]
    fn qualified_names_are_refused_and_never_rewritten() {
        for sql in [
            "select count(*) from public.plants",
            "select count(*) from PUBLIC.plants",
            "select count(*) from \"public\".plants",
            "select count(*) from public . plants",
            "insert into public.plants (id) values (1)",
            "create table public.beds (id integer)",
            "select public.plants.id from plants",
        ] {
            let r = not_allowed(PG, sql);
            assert_eq!(r.hint.as_deref(), Some(HINT_UNQUALIFIED_NAMES), "{sql}");
        }
        for sql in [
            "select count(*) from main.plants",
            "select count(*) from MAIN.plants",
            "delete from main.plants",
            "create table main.beds (id integer)",
        ] {
            let r = not_allowed(LITE, sql);
            assert_eq!(r.hint.as_deref(), Some(HINT_UNQUALIFIED_NAMES), "{sql}");
        }
        // A word or a string `public` that is not a schema is fine.
        assert_eq!(
            kind(PG, "select 'public.plants' as public from plants"),
            StatementKind::Read
        );
        assert_eq!(kind(LITE, "select 'main.plants'"), StatementKind::Read);
    }

    /// Review Q-1-3, N-B (backlog 2026-11-09 S-12): `UPDATE pg_settings` is `set_config` under
    /// another name. Every write to a catalog relation, and every schema change of a catalog
    /// object, is refused, however it is spelled.
    #[test]
    fn writes_to_the_catalog_never_run() {
        let catalog_hint = |r: &Refusal| {
            r.message.contains("system catalog")
                && r.hint.as_deref().is_some_and(|h| h.contains("own tables"))
        };
        for sql in [
            // The finding itself.
            "update pg_settings set setting = '0' where name = 'statement_timeout'",
            "update pg_catalog.pg_settings set setting = '0' where name = 'work_mem'",
            // Case, quotes and whitespace.
            "UPDATE PG_SETTINGS SET setting = '0' WHERE name = 'work_mem'",
            "update \"pg_catalog\".\"pg_settings\" set setting = '0'",
            "update pg_catalog . pg_settings set setting = '0'",
            "update /* x */ pg_settings s set setting = '0' where s.name = 'work_mem'",
            "update pg_catalog.pg_class set relname = 'x'",
            // Every write kind.
            "insert into pg_catalog.pg_class (relname) values ('x')",
            "insert into pg_description select * from pg_description",
            "delete from pg_catalog.pg_description",
            "delete from pg_largeobject where loid = 1",
            "truncate pg_class",
            "truncate table only plants, pg_catalog.pg_class",
            "merge into pg_settings s using plants p on s.name = p.name \
             when matched then update set setting = '0'",
            // Nested writes: data-modifying WITH, EXPLAIN (with and without ANALYZE).
            "with x as (update pg_settings set setting = '0' where name = 'work_mem' \
             returning name) select * from x",
            "with x as (select 1) update pg_settings set setting = '0'",
            "with a as (select 1), b as (delete from pg_catalog.pg_description returning 1) \
             select * from b",
            "explain analyze update pg_settings set setting = '0'",
            "explain update pg_settings set setting = '0'",
            "insert into plants (id) with x as (delete from pg_description returning 1) \
             select 1 from x",
            // The query of CREATE TABLE ... AS and CREATE VIEW ... AS (backlog 2026-11-09 S-16).
            "create table copy as with x as (update pg_settings set setting = '0' \
             where name = 'work_mem' returning name) select * from x",
            "create table copy as with x as (delete from pg_catalog.pg_description returning 1) \
             select * from x with no data",
            "create view v as with x as (update pg_settings set setting = '0' returning name) \
             select * from x",
            // Other catalog schemas.
            "insert into information_schema.sql_features (feature_id) values ('x')",
            "update pg_toast.pg_toast_1 set chunk_seq = 0",
            "delete from pg_temp.scratch",
            // Schema changes of catalog objects.
            "create index on pg_catalog.pg_class (relname)",
            "create index pg_x on plants (name)",
            "create trigger t before update on pg_settings for each row execute function f()",
            "alter table pg_catalog.pg_class add column x integer",
            "alter table pg_settings rename to settings",
            "comment on table pg_class is 'x'",
            "comment on column pg_catalog.pg_class.relname is 'x'",
            "drop table pg_catalog.pg_class",
            "drop view pg_settings",
            "create table pg_catalog.x (id integer)",
            "create table pg_x (id integer)",
            "create view pg_catalog.v as select 1",
            "select * into pg_catalog.copy from plants",
            "create function pg_catalog.f() returns integer language sql as 'select 1'",
        ] {
            let r = not_allowed(PG, sql);
            assert!(catalog_hint(&r), "{sql}: {r:?}");
        }
        for sql in [
            "update sqlite_master set sql = 'x'",
            "UPDATE SQLITE_SCHEMA SET sql = 'x'",
            "delete from temp.sqlite_master",
            "insert into sqlite_temp_master (name) values ('x')",
            "with x as (select 1) delete from sqlite_schema",
        ] {
            let r = not_allowed(LITE, sql);
            assert!(catalog_hint(&r), "{sql}: {r:?}");
        }
    }

    /// The catalog rule refuses writes only: reads of the catalog, writes that read it, and
    /// names that only look like catalog names still run.
    #[test]
    fn the_catalog_rule_leaves_reads_and_own_tables_alone() {
        for sql in [
            "select * from pg_settings",
            "select name, setting from pg_catalog.pg_settings where name = 'work_mem'",
            "select * from information_schema.columns",
            "with x as (select * from pg_class) select count(*) from x",
            "explain select * from pg_class",
        ] {
            assert_eq!(kind(PG, sql), StatementKind::Read, "{sql}");
        }
        for sql in [
            "insert into plants (name) select relname from pg_catalog.pg_class",
            "update plants set name = 'pg_settings' where id = 1",
            "update plants set name = c.relname from pg_class c where c.oid = plants.id",
            "delete from plants using pg_class c where c.relname = plants.name",
            "update plants set pg_note = 'x'",
            "insert into extensions_log (pg_x) values (1)",
        ] {
            assert_eq!(kind(PG, sql), StatementKind::Write, "{sql}");
        }
        for sql in [
            "create view plant_settings as select * from pg_settings",
            "create table plant_copy as select relname from pg_class",
            "create view plant_list as with x as (select name from plants) select * from x",
            "comment on column plants.pg_note is 'x'",
            "create index plants_name on plants (name)",
        ] {
            assert_eq!(kind(PG, sql), StatementKind::SchemaChange, "{sql}");
        }
        // On SQLite, `pg_` names are the database's own; sqlite_sequence may be written.
        assert_eq!(
            kind(LITE, "update pg_settings set setting = '0'"),
            StatementKind::Write
        );
        assert_eq!(
            kind(
                LITE,
                "update sqlite_sequence set seq = 0 where name = 'plants'"
            ),
            StatementKind::Write
        );
        assert_eq!(
            kind(LITE, "select * from sqlite_schema"),
            StatementKind::Read
        );
    }

    /// A query with a data-modifying `WITH` changes rows: it counts as a write, so a `mode:
    /// read` call gets `read_only_query` before the engine.
    #[test]
    fn a_data_modifying_with_is_a_write() {
        for sql in [
            "with x as (delete from plants returning id) select * from x",
            "with x as (insert into plants (id) values (1) returning id) select id from x",
            "with x as (select 1) update plants set name = 'x'",
            "with x as (select id from plants) delete from plants where id in (select id from x)",
        ] {
            assert_eq!(kind(PG, sql), StatementKind::Write, "{sql}");
        }
        assert_eq!(
            kind(PG, "with x as (select 1) select * from x"),
            StatementKind::Read
        );
    }

    #[test]
    fn refusal_codes_are_shared_error_codes() {
        assert_eq!(
            RefusalCode::StatementNotAllowed.error_code(),
            ErrorCode::StatementNotAllowed
        );
        assert_eq!(
            RefusalCode::ValidationFailed.error_code(),
            ErrorCode::ValidationFailed
        );
        assert_eq!(
            RefusalCode::StatementNotAllowed.as_str(),
            "statement_not_allowed"
        );
    }

    #[test]
    fn sqlite_file_statements_never_run() {
        for sql in [
            "attach database 'other.db' as other",
            "detach database other",
            "vacuum",
            "vacuum into 'x.db'",
            "select load_extension('x')",
            "select readfile('/etc/passwd')",
            "select writefile('x', 'y')",
            "pragma writable_schema = 1",
            "pragma journal_mode = delete",
            "pragma table_info = 1",
            "pragma key = 'x'",
        ] {
            not_allowed(LITE, sql);
        }
        for sql in [
            "pragma table_info('plants')",
            "PRAGMA index_list('plants')",
            "pragma foreign_key_list('plants')",
        ] {
            assert_eq!(kind(LITE, sql), StatementKind::Read, "{sql}");
        }
        // The parser takes a PRAGMA value only as a string or a number; a bare name does not
        // parse, so it is refused (fail closed).
        not_allowed(LITE, "pragma table_info(plants)");
        // PRAGMA is a SQLite statement only.
        not_allowed(PG, "pragma table_info('plants')");
    }

    #[test]
    fn unparsed_statements_are_refused() {
        for e in BOTH {
            for sql in ["selec 1", "select * from (", "select 'unterminated"] {
                let a = analyze(e, sql);
                assert_eq!(a.normalized, UNPARSED, "{e:?}: {sql}");
                assert_eq!(
                    a.verdict.unwrap_err().code,
                    RefusalCode::StatementNotAllowed
                );
            }
        }
    }

    #[test]
    fn deep_statements_neither_crash_nor_run() {
        // A long chain of operators: the parse and the drop recurse.
        let chain = format!("select {}", vec!["1"; 40_000].join("+"));
        let a = analyze(PG, &chain);
        assert!(!a.normalized.contains("+1"));
        let nested = format!("select {}1{}", "(".repeat(5_000), ")".repeat(5_000));
        assert!(analyze(PG, &nested).verdict.is_err());
    }

    /// Runs `f` on a thread and fails when it does not end in `secs` seconds. A parse that
    /// doubles its work per level never ends, and nothing can stop its thread.
    fn ends_within<T: Send + 'static>(
        secs: u64,
        what: &str,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(std::time::Duration::from_secs(secs))
            .unwrap_or_else(|e| panic!("{what}: the analysis did not end in {secs} s: {e}"))
    }

    /// `open` and `close` around `inner`, `levels` times.
    fn nested(levels: usize, open: &str, inner: &str, close: &str) -> String {
        format!("{}{inner}{}", open.repeat(levels), close.repeat(levels))
    }

    /// Deep review 1, SQL-1: a short statement whose nested `IN (...)` or `POSITION (...)` make
    /// the parser double its work per level is refused before the parse, on every path.
    #[test]
    fn nested_speculative_parses_are_refused_before_the_parser() {
        let allowed: std::collections::HashSet<String> = ["plants".to_string()].into();
        for (what, expr) in [
            ("in values", nested(22, "1 in (values (", "1", "), x)")),
            ("in subquery", nested(20, "1 in (((select ", "1", ") + 1))")),
            ("position", nested(40, "position(", "1", ")")),
            (
                "mixed, with comments",
                nested(20, "1 IN/**/(values (Position (", "1", ")), x)"),
            ),
        ] {
            let sql = format!("select {expr}");
            assert!(sql.len() < 1_000, "{what}: {} bytes", sql.len());
            for e in BOTH {
                let (text, tables) = (sql.clone(), allowed.clone());
                let (a, public, parsed) = ends_within(20, what, move || {
                    (
                        analyze(e, &text),
                        check_public_query(e, &text, &tables),
                        parse_sql(e, &text).map(|_| ()),
                    )
                });
                assert_eq!(a.normalized, UNPARSED, "{what}");
                for r in [
                    a.verdict.unwrap_err(),
                    public.unwrap_err(),
                    parsed.unwrap_err(),
                ] {
                    assert_eq!(r, too_nested(), "{e:?}: {what}");
                }
            }
        }
    }

    /// The other forms that the parser reads speculatively end, whatever their depth: this is the
    /// alarm for a new doubling after an update of `sqlparser` (SQL-1).
    #[test]
    fn other_nested_forms_end() {
        let forms = [
            ("(", ")"),
            ("((select ", ") + 1)"),
            ("lower(", ")"),
            ("cast(", " as text)"),
            ("cast(", ")"),
            ("extract(year from ", ")"),
            ("extract(", ")"),
            ("substring(", " from 1)"),
            ("trim(both ' ' from ", ")"),
            ("trim(", ")"),
            ("overlay(", ")"),
            ("ceil(", ")"),
            ("case when ", " then 1 end"),
            ("case ", ""),
            ("interval(", ")"),
            ("interval (", ") day"),
            ("array[", "]"),
            ("exists (select ", ")"),
            ("not ", ""),
            ("a.not-", ""),
            ("x.y(", ")"),
            ("coalesce(a => ", ")"),
            ("(select 1 from ((select ", ") a join b on true))"),
            ("(select 1 from (((", ")))"),
            // A word after a period is read as an expression first, then as a name.
            ("x.trim(", ")"),
            ("x.ceil(", ")"),
            ("x.cast(", " as text)"),
            // The special form fails at its end, then the text is read as a function call.
            ("ceil(", ", 'a')"),
            ("(select 1 from t tablesample (", "))"),
        ];
        let check = |what: &str, sql: String| {
            ends_within(60, what, move || {
                for e in BOTH {
                    analyze(e, &sql);
                }
            });
        };
        for (open, close) in forms {
            for levels in [12, 22, 45] {
                check(open, format!("select {}", nested(levels, open, "1", close)));
            }
        }
        // Two forms in turn: one can hide the failure that the parser remembers for the other.
        for (open_a, close_a) in forms {
            for (open_b, close_b) in forms {
                let (open, close) = (format!("{open_a}{open_b}"), format!("{close_b}{close_a}"));
                check(&open, format!("select {}", nested(11, &open, "1", &close)));
            }
        }
    }

    /// The bound does not touch the statements that people write.
    #[test]
    fn ordinary_nesting_and_long_lists_still_run() {
        let ids = vec!["1"; 45_000].join(",");
        for sql in [
            format!("select id from plants where id in ({ids})"),
            format!(
                "select id from plants where id in (select id from plants where id in ({ids}))"
            ),
            format!("select {}", nested(6, "1 in (select 1 where ", "true", ")")),
            "select position('a' in name), position('b' in (select 'abc')) from plants".to_string(),
        ] {
            for e in BOTH {
                let text = sql.clone();
                let a = ends_within(60, "ordinary", move || analyze(e, &text));
                assert_eq!(a.verdict, Ok(StatementKind::Read), "{e:?}: {:.80}", sql);
            }
        }
        // A long migration is over the fixed limit and has no nesting: the parser may read it.
        let word = Token::Number("1".into(), false);
        assert!(parse_work_is_bounded(&vec![word; 600_000]));
    }

    /// T-481: what the limit of the parser's work costs. Prints a table and checks nothing; the results
    /// are in docs/STEP2.md, "The numbers of SQL-SAFE". By hand: `cargo test --release -p ruum-core
    /// --lib measure_the_work -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement, by hand"]
    fn measure_the_work_of_the_parser() {
        let ids = |n: usize| vec!["12345"; n].join(", ");
        let nested = |levels: usize, inner: &str| {
            let open = "id in (select id from t where ".repeat(levels);
            format!("select 1 from t where {open}{inner}{}", ")".repeat(levels))
        };
        println!("characters | tokens | read | allowed | ms | statement");
        let mut cases = vec![
            (
                "a flat list".to_string(),
                format!("select 1 from t where id in ({})", ids(14_000)),
            ),
            (
                "a flat insert".to_string(),
                format!(
                    "insert into t values {}",
                    vec!["(1, 'a', null)"; 6_000].join(", ")
                ),
            ),
        ];
        for levels in [1, 2, 3, 4, 5, 6, 8, 10, 12, 14, 16, 18] {
            // The longest list at the deepest level that the limit still takes.
            let (mut low, mut high) = (0usize, 14_000usize);
            let sql = |n: usize| nested(levels, &format!("id in ({})", ids(n.max(1))));
            let fits = |n: usize| {
                let sql = sql(n);
                let tokens = Tokenizer::new(&*dialect(PG), &sql).tokenize().unwrap();
                sql.len() <= 100_000 && parse_work_is_bounded(&tokens)
            };
            while low < high {
                let mid = (low + high).div_ceil(2);
                if fits(mid) { low = mid } else { high = mid - 1 }
            }
            cases.push((format!("{levels} levels, a list of {low}"), sql(low)));
        }
        for levels in [15, 16, 17, 18] {
            cases.push((
                format!("{levels} nested parentheses of IN"),
                format!("select {}1{}", "1 in (".repeat(levels), ")".repeat(levels)),
            ));
        }
        for (what, sql) in cases {
            let tokens = Tokenizer::new(&*dialect(PG), &sql).tokenize().unwrap();
            let read = tokens
                .iter()
                .filter(|t| !matches!(t, Token::Whitespace(_)))
                .count();
            let allowed = parse_work_is_bounded(&tokens);
            let start = std::time::Instant::now();
            let verdict = analyze(PG, &sql).verdict.is_ok();
            let ms = start.elapsed().as_millis();
            println!(
                "{} | {} | {read} | {allowed} {verdict} | {ms} | {what}",
                sql.len(),
                tokens.len()
            );
        }
    }

    /// The normalized statement holds no literal of the statement as sent.
    #[test]
    fn the_normalizer_leaves_no_literal() {
        let cases: &[(EngineKind, &str, &str)] = &[
            (
                PG,
                "select * from people where email = 'alice@example.test' and age > 42",
                "select * from people where email = $L1 and age > $L2",
            ),
            (
                PG,
                "select $tag$secret dollar$tag$, $$another secret$$",
                "select $L1, $L2",
            ),
            (
                PG,
                "select E'escaped\\nsecret', U&'unicode secret', X'deadbeef', B'0101'",
                "",
            ),
            (PG, "select 3.14159, -7, 1e10, .5", ""),
            (
                PG,
                "select array[11, 12], '{13,14}'::int[] from t",
                "select array[$L1, $L2], $L3::int[] from t",
            ),
            (
                PG,
                "select 1 -- comment with secret-in-comment\n/* block secret-in-block */ from t",
                "select $L1 from t",
            ),
            (
                PG,
                "select * from t where name = 'it''s secret' and id = $1",
                "select * from t where name = $L1 and id = $1",
            ),
            (
                LITE,
                "select * from t where name = 'lite secret' and id = ?1 and b = x'cafe'",
                "select * from t where name = $L1 and id = ?1 and b = $L2",
            ),
            (
                PG,
                "insert into t (a, b) values ('v1 secret', 99), ('v2 secret', 100)",
                "insert into t (a, b) values ($L1, $L2), ($L3, $L4)",
            ),
            (
                PG,
                "select interval '3 days', date '2026-01-02', timestamptz '2026-01-02 03:04:05+00'",
                "",
            ),
            // Review Q-1, R-2: Postgres 16+ integer literals with a prefix.
            (
                PG,
                "select 0o17, 0b101, 0x1F, 1_000_000",
                "select $L1, $L2, $L3, $L4",
            ),
            // Review Q-1, R-3: SQLite reads a double-quoted word as a string (DQS).
            (
                LITE,
                "select \"Alice\" from plants where latin_name = \"Alice\"",
                "select $L1 from plants where latin_name = $L2",
            ),
        ];
        let secrets = [
            "alice", "42", "secret", "deadbeef", "0101", "3.14159", "7", "1e10", ".5", "11", "12",
            "13", "14", "99", "100", "3 days", "2026", "cafe", "o17", "b101", "x1F", "000",
            "Alice",
        ];
        for (engine, sql, expected) in cases {
            let a = analyze(*engine, sql);
            assert_ne!(a.normalized, UNPARSED, "{sql}");
            if !expected.is_empty() {
                assert_eq!(&a.normalized, expected, "{sql}");
            }
            for s in secrets {
                assert!(
                    !a.normalized.contains(s),
                    "{sql:?} -> {:?} still holds {s:?}",
                    a.normalized
                );
            }
            assert!(
                a.normalized.contains("$L1"),
                "{sql:?} -> {:?}",
                a.normalized
            );
        }
    }

    /// A prefixed integer where the parser fails or reads an alias still leaves no digits.
    #[test]
    fn prefixed_integers_leave_no_digits() {
        for sql in [
            "select * from plants where pin = 0b1011",
            "select 0o7531 as x",
            "select * from plants where pin = 0o7531 and id = 0x2A",
        ] {
            let a = analyze(PG, sql);
            for s in ["1011", "7531", "2A"] {
                assert!(!a.normalized.contains(s), "{sql:?} -> {:?}", a.normalized);
            }
        }
    }

    #[test]
    fn a_refused_statement_is_normalized_too() {
        let a = analyze(
            PG,
            "select * from public.users where email = 'bob@example.test'",
        );
        assert!(a.verdict.is_err());
        assert_eq!(a.normalized, "select * from public.users where email = $L1");
    }

    #[test]
    fn public_query_allows_only_public_schema_tables_and_blocks_catalogs_and_non_public() {
        let allowed: std::collections::HashSet<String> =
            ["plants".to_string(), "species".to_string()]
                .into_iter()
                .collect();
        // Allowed queries.
        for sql in [
            "select * from plants",
            "select id, latin_name from plants where id = $1 order by id limit 10",
            "select p.id, s.name from plants p join species s on p.species_id = s.id",
            "select extract(year from created_at) from plants",
            "select trim(both ' ' from latin_name) from plants",
            "select id from (select id from plants) p",
            "select cast(created_at as timestamp with time zone) from plants",
            "select \"Ä\" from plants",
            "select p.id from plants p join species s using (id)",
            "select id from plants where id in (select id from species)",
            "select 1 + 1",
        ] {
            assert!(
                check_public_query(PG, sql, &allowed).is_ok(),
                "expected allowed: {sql}"
            );
        }
        // Refused queries: non-public tables, subqueries, comma joins, catalogs, EXPLAIN, TVFs.
        for sql in [
            "select * from secret_table",
            "select * from plants, secret_table",
            "select * from plants join secret_table on plants.id = secret_table.id",
            "select * from plants where id in (select id from secret_table)",
            "select (select count(*) from secret_table) from plants",
            "with s as (select id from secret_table) select * from s",
            "with p as (select id from plants) select id from p",
            "select * from (with secret_table as (select 1) select 1) as x, secret_table",
            "with plants as (select * from plants) select * from plants",
            "with recursive r(n) as (select 1) select n from r",
            "select * from plants natural join species",
            "select id, count(*) from plants group by rollup(1)",
            "select id, count(*) from plants group by cube(id)",
            "select id, count(*) from plants group by grouping sets ((id), ())",
            "select * from Ä",
            "select ä from plants",
            "select * from pg_class",
            "select * from information_schema.tables",
            "select to_regclass('secret_table')",
            "select 'secret_table'::regclass",
            "select current_user",
            "select * from generate_series(1, 10)",
            "explain select * from plants",
            "select * from other_schema.plants",
            "select * from plants cross join lateral (select 1) x",
        ] {
            assert!(
                check_public_query(PG, sql, &allowed).is_err(),
                "expected refused: {sql}"
            );
        }
        // Final Kimi review of V-1b: Postgres cuts names to 63 bytes, so a longer alias could
        // name a hidden 63-byte column. A 63-byte name passes; 64 bytes (quoted or not) does not.
        let n63 = "h".repeat(63);
        let n64 = "h".repeat(64);
        assert!(
            check_public_query(PG, &format!("select id as \"{n63}\" from plants"), &allowed)
                .is_ok()
        );
        assert!(
            check_public_query(PG, &format!("select id as {n63} from plants"), &allowed).is_ok()
        );
        for sql in [
            format!("select array_agg(id) as \"{n64}\" from plants group by \"{n64}\""),
            format!("select id as {n64} from plants"),
            format!("select id from plants as {n64}"),
        ] {
            let r = check_public_query(PG, &sql, &allowed).unwrap_err();
            assert_eq!(r.code, RefusalCode::StatementNotAllowed, "{sql}");
        }
        // A doubled quote is one byte of the name: 62 letters and `""` make a 63-byte name.
        let quoted = format!("{}\"\"", "h".repeat(62));
        assert!(
            check_public_query(
                PG,
                &format!("select id as \"{quoted}\" from plants"),
                &allowed
            )
            .is_ok()
        );
        assert!(
            check_public_query(EngineKind::Sqlite, "pragma table_info('plants')", &allowed)
                .is_err()
        );
        assert!(
            check_public_query(EngineKind::Sqlite, "select * from sqlite_master", &allowed)
                .is_err()
        );
    }

    /// The names and flags that an approval of an agent's statement uses (card A2W).
    #[test]
    fn target_names_and_flags_come_from_the_syntax_tree() {
        const LITE: EngineKind = EngineKind::Sqlite;
        let names = |engine, sql: &str| {
            let a = analyze(engine, sql);
            assert!(a.verdict.is_ok(), "{sql}: {:?}", a.verdict);
            a.tables
        };
        assert_eq!(names(PG, "DELETE FROM Plants"), ["plants"]);
        assert_eq!(names(PG, r#"UPDATE "MixedCase" SET a = 1"#), ["MixedCase"]);
        // The normalized text of SQLite hides a quoted name, the list does not.
        assert_eq!(names(LITE, r#"delete from "My plants""#), ["My plants"]);
        assert_eq!(names(PG, "TRUNCATE orders, plants"), ["orders", "plants"]);
        assert_eq!(names(PG, "DROP TABLE a, b, a"), ["a", "b"]);
        assert_eq!(names(PG, "ALTER TABLE orders ADD x int"), ["orders"]);
        // A schema stays visible, and a dot inside a name cannot look like one.
        assert_eq!(names(PG, "drop table extensions.t"), ["extensions.t"]);
        assert_eq!(names(PG, r#"drop table "a.b""#), [r#""a.b""#]);
        assert_eq!(names(PG, r#"drop table "a""b""#), [r#""a""b""#]);
        assert_eq!(names(PG, r#"drop table "a""""b""#), [r#""a""""b""#]);
        // The name that Postgres stores and acts on: 63 bytes.
        let long = format!("delete from \"{}\"", "a".repeat(64));
        assert_eq!(names(PG, &long), ["a".repeat(63)]);
        let long = format!("drop table {}", "õ".repeat(40));
        assert_eq!(names(PG, &long), ["õ".repeat(31)]);
        assert_eq!(names(PG, "delete from ÄB"), ["Äb"]);
        assert_eq!(names(PG, "comment on column t.c is null"), ["t"]);
        assert_eq!(names(PG, "create index i on t (c)"), ["t"]);
        assert_eq!(names(PG, "select 1 as x into made"), ["made"]);
        assert_eq!(
            names(
                PG,
                "WITH x AS (DELETE FROM t1 RETURNING id) UPDATE t2 SET y = 1"
            ),
            ["t1", "t2"]
        );
        assert!(names(PG, "SELECT * FROM plants").is_empty());

        assert!(analyze(PG, "DROP TABLE orders").is_drop);
        assert!(!analyze(PG, "ALTER TABLE orders ADD x int").is_drop);
        assert!(!analyze(PG, "ALTER TABLE t ADD x numeric").hides_literal);
        assert!(analyze(PG, "ALTER TABLE t ADD x integer DEFAULT 0").hides_literal);
        assert!(analyze(PG, "ALTER TABLE t ADD x text DEFAULT 'a'").hides_literal);
        assert!(analyze(PG, "ALTER TABLE t ADD x text DEFAULT $$a$$").hides_literal);
        assert!(analyze(LITE, r#"drop table "My plants""#).hides_literal);
    }

    /// Only a `TRUNCATE` of plain names is one that the engine may run for an agent.
    #[test]
    fn cascade_is_found_outside_foreign_key_actions() {
        for (sql, found) in [
            ("drop table a cascade", true),
            ("drop table a /* x */ CaScAdE", true),
            ("alter table a drop column b cascade", true),
            ("drop table delete cascade", true),
            ("drop table a", false),
            (r#"drop table "cascade""#, false),
            (
                "create table a (b int references c on delete cascade on update cascade)",
                false,
            ),
        ] {
            assert_eq!(drops_with_cascade(PG, sql), found, "{sql}");
        }
    }

    #[test]
    fn a_plain_truncate_has_names_only() {
        for sql in ["truncate a", "truncate table a, \"B\"", "truncate only a"] {
            assert_eq!(analyze(PG, sql).truncate, Some(Truncate::Plain), "{sql}");
        }
        for sql in [
            "truncate a cascade",
            "truncate a restrict",
            "truncate a restart identity",
            "truncate a *",
            "truncate extensions.a",
            r#"truncate "a.b""#,
            r#"truncate "a""b""#,
        ] {
            let a = analyze(PG, sql);
            assert!(
                a.verdict.is_err() || a.truncate == Some(Truncate::Other),
                "{sql}: {a:?}"
            );
        }
        assert_eq!(analyze(PG, "delete from a").truncate, None);
    }

    /// T-573: the names that a change can use as a function.
    #[test]
    fn names_that_can_be_calls() {
        for (sql, want) in [
            (
                "insert into a select f(1), \"G\" /* x */ (2) from b",
                Some(vec!["f", "g"]),
            ),
            ("insert into a select b.f from b", Some(vec!["f"])),
            (
                "alter table a alter column b set default f()",
                Some(vec!["f"]),
            ),
            ("update a set b = c", Some(vec!["c"])),
            ("alter table a add column b text", Some(vec![])),
            ("drop function f(integer)", None),
            ("create view v as select f(1) as x", None),
            (
                "drop function f(integer); insert into a select f(1)",
                Some(vec!["f"]),
            ),
        ] {
            let got = called_names(PG, sql);
            let got: Option<Vec<&str>> = got.as_ref().map(|names| {
                let names = names.iter().map(String::as_str);
                names.filter(|n| *n != "a").collect()
            });
            assert_eq!(got, want, "{sql}");
        }
        // A text that does not parse: the words still count.
        assert!(called_names(PG, "do $$ $$ f(1) (").is_some_and(|n| n.contains("f")));
        // An escaped name is any name.
        for sql in [
            r#"insert into a select U&"\0066"(1)"#,
            r#"alter table a add constraint c check (u&"\0066"(b) > 0)"#,
        ] {
            assert_eq!(secret_reach(PG, sql), SecretReach::Everything, "{sql}");
        }
    }

    /// T-573: the forms of a change that run code which the tables have already. Measured on Postgres 17
    /// with an index, a check and a policy that call a function.
    #[test]
    fn the_forms_that_run_code_of_the_rows() {
        use RowCode::*;
        for (sql, want) in [
            ("alter table a validate constraint c", Both),
            (
                "alter table a add column b integer, validate constraint c",
                Both,
            ),
            (
                "create table b (id integer); alter table a validate constraint c",
                Both,
            ),
            (
                "alter table a add column b uuid default gen_random_uuid()",
                Own,
            ),
            (
                "alter table a add column b text default gen_random_uuid()::text",
                Own,
            ),
            // A cast to a domain in the default: Postgres 17 does not write the table again.
            (
                "alter table a add column b integer default (1::some_domain)::integer",
                Nothing,
            ),
            ("alter table a add column b serial", Own),
            ("alter table a add column b some_domain", Own),
            ("alter table a add column b string", Own),
            ("alter table a enable trigger t", Both),
            ("no statement", Both),
            ("alter table a add column b integer", Nothing),
            ("alter table a add column b float", Nothing),
            (
                "alter table a add column b float(3) default -1::real",
                Nothing,
            ),
            (
                "alter table a add column b jsonb default '{}'::jsonb",
                Nothing,
            ),
            ("alter table a add column b text[] default '{}'", Nothing),
            (
                "alter table a add column b timestamptz not null default now()",
                Nothing,
            ),
            (
                "alter table a add column b integer default 1 check (b > 0)",
                Nothing,
            ),
            ("alter table a add constraint c check (b > 0)", Nothing),
            ("alter table a add constraint c unique (b)", Nothing),
            (
                "alter table a add constraint c unique using index i",
                Nothing,
            ),
            (
                "alter table a add constraint c exclude using gist (b with =)",
                Nothing,
            ),
            ("alter table a add primary key (b)", Own),
            ("alter table a add primary key using index i", Own),
            ("alter table a add column b integer primary key", Own),
            ("alter table a drop column b", Nothing),
            ("alter table a alter column b set not null", Own),
            ("alter table a alter column b drop not null", Nothing),
            ("alter table a alter column b type bigint", Both),
            ("alter table a rename column b to c", Nothing),
            // A new foreign key goes through the rows of both tables, unless it leaves them out.
            ("alter table a add foreign key (b) references c", Both),
            (
                "alter table a add constraint f foreign key (b) references c (d) on delete cascade",
                Both,
            ),
            (
                "alter table a add constraint f foreign key (b) references c not valid",
                Nothing,
            ),
            (
                "alter table a add constraint f foreign key (b) references c not valid, \
                 add constraint g foreign key (b) references d",
                Both,
            ),
            ("alter table a add column b integer references c", Both),
            (
                "alter table a add column b integer default 1 references c",
                Both,
            ),
            ("create table b (id integer references c)", Nothing),
            // The other statements: only known forms do not count.
            ("create table b as select 1 as id", Both),
            ("create view v as select id from a", Nothing),
            ("create materialized view v as select id from a", Both),
            ("alter index i rename to j", Nothing),
            ("alter type t add value 'x'", Nothing),
            ("comment on table a is 'x'", Nothing),
            ("drop table a", Nothing),
            ("insert into a values (1)", Referred),
            ("delete from a", Referred),
            (
                "with x as (delete from a returning b) select b from x",
                Referred,
            ),
            ("select b from a", Nothing),
            ("truncate a", Nothing),
            ("alter table a add column b serial references c", Both),
            ("analyze a", Both),
            ("vacuum full a", Both),
            (
                "create trigger t before insert on a for each row execute function f()",
                Both,
            ),
            ("copy a from stdin", Both),
            ("alter table a alter column b set default 1", Nothing),
            ("create index i on a (b)", Nothing),
            (
                "create table b (id uuid default gen_random_uuid())",
                Nothing,
            ),
        ] {
            assert_eq!(row_code(PG, sql), want, "{sql}");
        }
    }

    /// Card A2W (review): only known forms of a schema change move no value.
    #[test]
    fn the_reach_of_a_schema_change_fails_closed() {
        use SecretReach::*;
        for (sql, want) in [
            ("create table a (id integer primary key)", Nothing),
            ("create view a as select * from b", Nothing),
            ("create index i on a (b)", Nothing),
            ("drop table a", Nothing),
            (
                "alter table a add column b text not null default 'x'",
                Nothing,
            ),
            (
                "alter table a add column b timestamptz default now()",
                Nothing,
            ),
            ("alter table a drop column b", Nothing),
            ("alter table a rename column b to c", Names),
            ("alter table a rename to c", Names),
            ("alter table a alter column b type text", Names),
            ("insert into a select b from c", Rows),
            ("select f()", Rows),
            ("alter table a alter column b type text using c", Everything),
            ("alter table a add column b text default f()", Everything),
            (
                "alter table a add column b text generated always as (c) stored",
                Everything,
            ),
            ("create table a (like b including defaults)", Rows),
            ("create table a () inherits (b)", Rows),
            ("create table a partition of b default", Rows),
            ("create table a as select 1", Everything),
            ("select b into c from a", Everything),
            ("create materialized view a as select b from c", Everything),
            (
                "create function f() returns text language sql return 'x'",
                Everything,
            ),
            ("do $$ begin null; end $$", Everything),
            ("no statement", Everything),
            (
                "create table a (id integer); alter table b rename to c",
                Names,
            ),
        ] {
            assert_eq!(secret_reach(PG, sql), want, "{sql}");
            let takes = [
                "like b",
                "inherits",
                "partition of",
                "no statement",
                "do $$",
            ];
            assert_eq!(
                copies_defaults(PG, sql),
                takes.iter().any(|t| sql.contains(t)),
                "{sql}"
            );
        }
    }
}
