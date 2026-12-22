//! Parser-based (AST) public SQL validator with real lexical scopes (card PUBQ-2, backlog T-249).
//!
//! Replaces the token heuristics of V-1b with a fail-closed allow-list walk over the `sqlparser`
//! AST (`PostgreSqlDialect` and `SQLiteDialect`). Every AST variant not explicitly allowed is
//! refused.
//!
//! Two entry points share one AST walker:
//!
//! - [`check_public_structure`]: verifies that the input is a single read-only `SELECT` query
//!   referencing only unqualified tables/views in `allowed_tables` (within [`PUBLIC_MAX_TABLES`]),
//!   with no `WITH`, `LATERAL`, `NATURAL JOIN`, `ROLLUP`/`CUBE`/`GROUPING SETS`, locking clauses,
//!   table-valued functions, system catalogs, metadata probing functions or forbidden identifiers,
//!   and with no function outside the allow-list of the engine ([`super::public_functions`]).
//! - [`check_public_hidden_columns`]: performs scoped column-class resolution over the same AST,
//!   ensuring that `personal`, `secret` and unconfirmed columns appear ONLY as plain column
//!   projections of the top-level `SELECT` list (never in `WHERE`, `JOIN ON`, `USING`, `GROUP BY`,
//!   `HAVING`, `ORDER BY`, `DISTINCT`, `UNION`/`INTERSECT`/`EXCEPT`, subqueries, derived tables,
//!   window functions, `FILTER`, `CASE`, functions, expressions or whole-row references). Also
//!   returns the exact set of base tables/views referenced by the query so SQLite's post-execution
//!   source-table check only permits view base tables when the query actually read a listed view.

use super::postgres_mask::{ClassMap, stricter};
use super::public::PUBLIC_MAX_TABLES;
use super::public_functions;
use super::rules::{
    HINT_HIDDEN_COLUMN_NOT_QUERYABLE, HINT_PUBLIC_QUERY_NOT_ALLOWED,
    HINT_TABLE_NOT_IN_PUBLIC_SCHEMA, PUBLIC_FORBIDDEN_NAMES, PUBLIC_XML_PREFIXES, Refusal,
    RefusalCode,
};
use ruum_dbengine::{DataClass, EngineKind};
use sqlparser::ast::{
    Distinct, Expr, FunctionArg, FunctionArgExpr, FunctionArgumentClause, FunctionArguments,
    GroupByExpr, Ident, JoinConstraint, JoinOperator, JsonPathElem, LimitClause, ObjectName,
    OrderByKind, Query, Select, SelectItem, SelectItemQualifiedWildcardKind, SetExpr, Statement,
    TableAlias, TableFactor, TableWithJoins, Value, WildcardAdditionalOptions, WindowFrameBound,
    WindowType,
};
use std::collections::{BTreeSet, HashSet};

/// The stack size of the AST parse thread (matches `rules::PARSE_STACK_BYTES`).
const PARSE_STACK_BYTES: usize = 64 * 1024 * 1024;

/// Postgres system columns and SQLite rowid aliases that are never public-schema data columns.
const FORBIDDEN_SYSTEM_COLUMNS: &[&str] = &[
    "ctid", "tableoid", "xmin", "xmax", "cmin", "cmax", "rowid", "_rowid_", "oid",
];

/// Data type names that probe catalog OIDs or internal metadata (`'x'::regclass`, etc.).
const FORBIDDEN_CAST_TYPES: &[&str] = &[
    "regclass",
    "regproc",
    "regprocedure",
    "regoper",
    "regoperator",
    "regtype",
    "regrole",
    "regnamespace",
    "regconfig",
    "regdictionary",
    "regcollation",
];

/// Outcome of the full AST privacy and public-schema check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicAstOutcome {
    /// True when the query references any hidden (`personal`, `secret` or unconfirmed) column
    /// outside plain top-level `SELECT` projections (or fails any scoped privacy rule).
    pub uses_hidden: bool,
    /// Exact distinct base tables/views referenced anywhere in the query (canonicalized to the
    /// database's relation names where known, or lower-cased as written).
    pub referenced_tables: BTreeSet<String>,
}

fn run_on_large_stack<T, F>(name: &str, f: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(PARSE_STACK_BYTES)
        .spawn(f)
        .ok()?
        .join()
        .ok()
}

fn not_allowed(msg: impl Into<String>, hint: &'static str) -> Refusal {
    Refusal {
        code: RefusalCode::StatementNotAllowed,
        message: msg.into(),
        hint: Some(hint.to_string()),
    }
}

fn table_not_public() -> Refusal {
    not_allowed(
        "this table or view is not in the database's public schema",
        HINT_TABLE_NOT_IN_PUBLIC_SCHEMA,
    )
}

fn hidden_not_queryable() -> Refusal {
    not_allowed(
        "personal and secret columns cannot be used in filters, joins, grouping, ordering or \
         expressions on a public database",
        HINT_HIDDEN_COLUMN_NOT_QUERYABLE,
    )
}

fn query_not_allowed(msg: impl Into<String>) -> Refusal {
    not_allowed(msg, HINT_PUBLIC_QUERY_NOT_ALLOWED)
}

fn unparsed() -> Refusal {
    Refusal {
        code: RefusalCode::StatementNotAllowed,
        message: "the server could not parse the statement, and it runs only statements that it \
                  can check"
            .into(),
        hint: Some(HINT_PUBLIC_QUERY_NOT_ALLOWED.to_string()),
    }
}

/// Checks whether a name is forbidden on the public query path (system catalogs, metadata probing
/// functions, platform `ruum_*` objects, SQLite internals, Postgres system columns).
fn is_forbidden_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("pg_")
        || lower.starts_with("sqlite_")
        || lower.starts_with("ruum_")
        || PUBLIC_FORBIDDEN_NAMES.contains(&lower.as_str())
        || PUBLIC_XML_PREFIXES.iter().any(|p| lower.starts_with(p))
}

fn is_forbidden_system_column(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    FORBIDDEN_SYSTEM_COLUMNS.contains(&lower.as_str())
}

/// Normalizes an AST identifier according to `engine` folding rules.
///
/// - Postgres: unquoted folds to ASCII lowercase; quoted keeps exact case.
/// - SQLite: always folds to ASCII lowercase (case-insensitive matching).
fn norm_ident(engine: EngineKind, ident: &Ident) -> String {
    match engine {
        EngineKind::Sqlite => ident.value.to_ascii_lowercase(),
        EngineKind::Postgres => {
            if ident.quote_style.is_some() {
                ident.value.clone()
            } else {
                ident.value.to_ascii_lowercase()
            }
        }
    }
}

/// Whether two AST identifiers match under `engine` rules.
fn idents_match(engine: EngineKind, a: &Ident, b: &Ident) -> bool {
    norm_ident(engine, a) == norm_ident(engine, b)
}

/// Resolves an identifier against `allowed_tables`, returning the canonical entry name from
/// `allowed_tables` when allowed.
fn resolve_allowed_table<'a>(
    engine: EngineKind,
    ident: &Ident,
    allowed_tables: &'a HashSet<String>,
) -> Option<&'a str> {
    match engine {
        EngineKind::Sqlite => allowed_tables
            .iter()
            .find(|t| t.eq_ignore_ascii_case(&ident.value))
            .map(String::as_str),
        EngineKind::Postgres => {
            if ident.quote_style.is_some() {
                allowed_tables.get(&ident.value).map(String::as_str)
            } else {
                let lower = ident.value.to_ascii_lowercase();
                allowed_tables.get(&lower).map(String::as_str)
            }
        }
    }
}

/// Checks an identifier for unquoted non-ASCII (Postgres case-folding divergence) and forbidden
/// prefixes/names.
fn check_ident_hygiene(ident: &Ident) -> Result<(), Refusal> {
    if ident.quote_style.is_none() && !ident.value.is_ascii() {
        return Err(query_not_allowed(
            "quote a name outside ASCII in a public database query",
        ));
    }
    if is_forbidden_name(&ident.value) {
        return Err(query_not_allowed(
            "system catalogs and metadata functions are not visible on a public database",
        ));
    }
    // `ALL` is a reserved word in both engines; the dialects read an unquoted `all` in some
    // places (`ORDER BY ALL`) as a name. Refuse it, so it can never mean "every column".
    if ident.quote_style.is_none() && ident.value.eq_ignore_ascii_case("all") {
        return Err(query_not_allowed(
            "ALL is not allowed as a name in a public database query; quote the name",
        ));
    }
    Ok(())
}

/// Extracts the single unqualified identifier from an `ObjectName`, refusing multi-part
/// (schema/catalog-qualified) names and non-identifier parts.
fn single_ident(name: &ObjectName) -> Result<&Ident, Refusal> {
    if name.0.len() != 1 {
        return Err(table_not_public());
    }
    let Some(ident) = name.0[0].as_ident() else {
        return Err(table_not_public());
    };
    check_ident_hygiene(ident)?;
    Ok(ident)
}

/// The names of the types that a public query on Postgres may cast to: the first word of the type.
/// Every relation of the database has a row type of the same name, so any other name in a cast
/// could name a table that is not public and show its columns (deep review 1, SQL-7). Postgres
/// finds its own types before a relation of the same name; for the types of an extension see
/// [`EXTENSION_TYPES`].
const POSTGRES_TYPES: &[&str] = &[
    // Numbers, truth values, text and bytes.
    "smallint",
    "integer",
    "int",
    "bigint",
    "int2",
    "int4",
    "int8",
    "numeric",
    "decimal",
    "dec",
    "real",
    "float",
    "float4",
    "float8",
    "double",
    "boolean",
    "bool",
    "text",
    "varchar",
    "char",
    "character",
    "bpchar",
    "citext",
    "bytea",
    // Dates and times.
    "date",
    "time",
    "timetz",
    "timestamp",
    "timestamptz",
    "interval",
    // Others.
    "uuid",
    "json",
    "jsonb",
    "inet",
    "tsvector",
    "tsquery",
    "point",
    "polygon",
    // PostGIS.
    "geometry",
    "geography",
];

/// The names of [`POSTGRES_TYPES`] that an extension makes. A database without the extension can
/// have a table of that name, whose row type a cast would name.
const EXTENSION_TYPES: &[&str] = &["citext", "geometry", "geography"];

/// The words that follow the name of a type. Alone each can be the name of a table
/// (`null::year`), so none of them starts a type.
const POSTGRES_TYPE_WORDS: &[&str] = &[
    "precision",
    "varying",
    "with",
    "without",
    "time",
    "zone",
    "year",
    "month",
    "day",
    "hour",
    "minute",
    "second",
    "to",
    // The kinds of a PostGIS type: `geometry(Point, 4326)`.
    "point",
    "linestring",
    "polygon",
    "multipoint",
    "multilinestring",
    "multipolygon",
    "geometrycollection",
];

/// The words of the text of a type.
fn type_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
}

/// Whether a type starts with a name of [`POSTGRES_TYPES`] and every other word of it is on
/// [`POSTGRES_TYPE_WORDS`] or a number (a length, a scale). A quoted or a qualified name and a
/// name outside ASCII are not. `double` is a type of Postgres only as `double precision`.
fn is_listed_postgres_type(text: &str) -> bool {
    if !text.is_ascii() || text.contains(['"', '.']) {
        return false;
    }
    let mut words = type_words(text);
    let Some(name) = words.next() else {
        return false;
    };
    let rest: Vec<&str> = words.collect();
    POSTGRES_TYPES.contains(&name)
        && (name != "double" || rest.first() == Some(&"precision"))
        && rest
            .iter()
            .all(|w| w.bytes().all(|b| b.is_ascii_digit()) || POSTGRES_TYPE_WORDS.contains(w))
}

/// Checks a SQL `DataType` string against forbidden catalog/OID cast targets (`regclass`, etc.),
/// and on Postgres against the list of [`is_listed_postgres_type`] (SQLite has no row types).
fn check_data_type(engine: EngineKind, dt: &sqlparser::ast::DataType) -> Result<(), Refusal> {
    let text = dt.to_string().to_ascii_lowercase();
    if engine == EngineKind::Postgres && !is_listed_postgres_type(&text) {
        return Err(query_not_allowed(
            "a public database query casts only to the common types (numbers, text, boolean, \
             dates and times, uuid, json, geometry), written without quotes",
        ));
    }
    for word in text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        if word.is_empty() {
            continue;
        }
        if FORBIDDEN_CAST_TYPES.contains(&word) || is_forbidden_name(word) {
            return Err(query_not_allowed(
                "system catalogs and metadata types are not visible on a public database",
            ));
        }
    }
    Ok(())
}

/// A relation bound in a `FROM` / `JOIN` lexical scope.
#[derive(Clone, Debug)]
enum ScopeRelation {
    /// A real base table or view in `public_schema`.
    Base {
        /// Exposed name (alias if present, else table name), normalized for `engine`.
        exposed: String,
        /// Canonical table name in `allowed_tables` / `ClassMap`.
        table: String,
        /// If the table had an explicit column alias list (`FROM t AS a(x, y)`), we cannot map
        /// positions to column names, so every column inherits the table's strictest class.
        opaque_class: Option<DataClass>,
    },
    /// A derived subquery `(SELECT ...) AS sub`. Because subqueries are validated with
    /// `allow_hidden_projection = false`, every column produced by a valid derived table is
    /// guaranteed `DataClass::Normal`.
    Derived {
        exposed: String,
        /// Known output column names (normalized); `None` if the subquery projected a wildcard.
        columns: Option<HashSet<String>>,
    },
}

impl ScopeRelation {
    fn exposed(&self) -> &str {
        match self {
            ScopeRelation::Base { exposed, .. } | ScopeRelation::Derived { exposed, .. } => exposed,
        }
    }

    fn strictest_class(&self, classes: Option<&ClassMap>) -> DataClass {
        match self {
            ScopeRelation::Base {
                table,
                opaque_class,
                ..
            } => {
                if let Some(cls) = opaque_class {
                    return *cls;
                }
                match classes {
                    Some(map) => map.strictest_table_class(table),
                    None => DataClass::Normal,
                }
            }
            ScopeRelation::Derived { .. } => DataClass::Normal,
        }
    }

    /// Resolves `col` on this relation when `classes` is present. Returns `None` if this
    /// relation does not have `col` (or `Some(Personal)` if `opaque_class` is set on a base table).
    fn column_class(
        &self,
        engine: EngineKind,
        col: &Ident,
        classes: &ClassMap,
    ) -> Option<DataClass> {
        match self {
            ScopeRelation::Base {
                table,
                opaque_class,
                ..
            } => {
                if let Some(cls) = opaque_class {
                    return Some(*cls);
                }
                classes.resolve_column(engine, table, &col.value, col.quote_style.is_some())
            }
            ScopeRelation::Derived { columns, .. } => match columns {
                Some(cols) => cols
                    .contains(&norm_ident(engine, col))
                    .then_some(DataClass::Normal),
                None => Some(DataClass::Normal),
            },
        }
    }
}

/// Lexical scope of one `SELECT` block.
#[derive(Clone, Debug, Default)]
struct Scope {
    relations: Vec<ScopeRelation>,
}

impl Scope {
    fn find_relation(&self, engine: EngineKind, name: &Ident) -> Option<&ScopeRelation> {
        let key = norm_ident(engine, name);
        self.relations.iter().find(|r| r.exposed() == key)
    }

    fn push_relation(&mut self, rel: ScopeRelation) -> Result<(), Refusal> {
        if self.relations.iter().any(|r| r.exposed() == rel.exposed()) {
            return Err(query_not_allowed(
                "duplicate table name or alias in FROM clause",
            ));
        }
        self.relations.push(rel);
        Ok(())
    }

    fn strictest_all(&self, classes: Option<&ClassMap>) -> DataClass {
        if self.relations.is_empty() {
            return DataClass::Normal;
        }
        self.relations
            .iter()
            .map(|r| r.strictest_class(classes))
            .fold(DataClass::Normal, stricter)
    }
}

/// Output columns of a validated `Query` (used when a query appears as a derived table in `FROM`).
#[derive(Clone, Debug)]
struct QueryShape {
    /// Known output column names (normalized for `engine`); `None` if a wildcard was projected.
    columns: Option<HashSet<String>>,
}

/// Stateful AST validator for a single public query.
struct Validator<'a> {
    engine: EngineKind,
    allowed_tables: &'a HashSet<String>,
    /// Present during Phase 2 (privacy/hidden-column check); `None` during Phase 1 (structural).
    classes: Option<&'a ClassMap>,
    /// All tables in the database (including non-public) when available, to block cross-table
    /// alias shadowing.
    all_tables: Option<&'a ClassMap>,
    /// Distinct base tables referenced anywhere in the AST.
    referenced_tables: BTreeSet<String>,
    /// Set to `true` when any hidden-column violation is encountered (in Phase 2).
    hidden_violation: bool,
}

impl<'a> Validator<'a> {
    /// [`check_data_type`], and no type of an extension whose name is also a table of the
    /// database ([`EXTENSION_TYPES`]; Phase 2 only, which knows the tables).
    fn check_type(&self, dt: &sqlparser::ast::DataType) -> Result<(), Refusal> {
        check_data_type(self.engine, dt)?;
        if self.engine == EngineKind::Postgres
            && let Some(all) = self.all_tables
        {
            let text = dt.to_string().to_ascii_lowercase();
            if let Some(name) = type_words(&text).next()
                && EXTENSION_TYPES.contains(&name)
                && all.table_names().any(|t| t == name)
            {
                return Err(query_not_allowed(
                    "this type has the name of a table of the database",
                ));
            }
        }
        Ok(())
    }

    fn record_table(&mut self, canonical: &str) -> Result<(), Refusal> {
        self.referenced_tables.insert(canonical.to_string());
        if self.referenced_tables.len() > PUBLIC_MAX_TABLES {
            return Err(query_not_allowed(format!(
                "a public database query can name at most {PUBLIC_MAX_TABLES} tables"
            )));
        }
        Ok(())
    }

    fn validate_root_statement(&mut self, stmt: &Statement) -> Result<(), Refusal> {
        let Statement::Query(query) = stmt else {
            return Err(query_not_allowed(
                "only read-only SELECT queries run on a public database (EXPLAIN and PRAGMA are \
                 not allowed)",
            ));
        };
        let mut scopes = Vec::new();
        self.validate_query(query, &mut scopes, true)?;
        Ok(())
    }

    fn validate_query(
        &mut self,
        query: &Query,
        outer_scopes: &mut Vec<Scope>,
        is_top_level: bool,
    ) -> Result<QueryShape, Refusal> {
        // Refuse `WITH` / CTEs (Kimi review of V-1b, finding 1).
        if query.with.is_some() {
            return Err(query_not_allowed(
                "WITH is not allowed in a public database query; use a subquery in FROM",
            ));
        }
        // Refuse row locking (`FOR UPDATE` / `FOR SHARE`), `FOR JSON`/`FOR XML`, ClickHouse
        // `SETTINGS` / `FORMAT`, and pipe operators.
        if !query.locks.is_empty()
            || query.for_clause.is_some()
            || query.settings.is_some()
            || query.format_clause.is_some()
            || !query.pipe_operators.is_empty()
        {
            return Err(query_not_allowed(
                "locking and extended query clauses are not allowed on a public database",
            ));
        }

        match query.body.as_ref() {
            SetExpr::Select(select) => {
                self.validate_select_with_outer(select, query, outer_scopes, is_top_level)
            }
            SetExpr::SetOperation { left, right, .. } => {
                // Set operations (`UNION`, `INTERSECT`, `EXCEPT`) deduplicate or combine branches,
                // so neither branch may touch or project hidden columns.
                let left_shape = self.validate_set_expr(left, outer_scopes, false)?;
                let _right_shape = self.validate_set_expr(right, outer_scopes, false)?;
                // Check outer ORDER BY / LIMIT / FETCH against an empty FROM scope (every output
                // column is already proven Normal; column names still checked against ClassMap).
                let empty_scope = Scope::default();
                outer_scopes.push(empty_scope);
                let res = self.validate_order_limit_fetch(query, outer_scopes, false, &[], &[]);
                outer_scopes.pop();
                res?;
                Ok(left_shape)
            }
            SetExpr::Query(inner) => {
                // Parenthesized query `(SELECT ...)`: never allow hidden projections so an outer
                // clause cannot sort/limit/combine them.
                let shape = self.validate_query(inner, outer_scopes, false)?;
                let empty_scope = Scope::default();
                outer_scopes.push(empty_scope);
                let res = self.validate_order_limit_fetch(query, outer_scopes, false, &[], &[]);
                outer_scopes.pop();
                res?;
                Ok(shape)
            }
            SetExpr::Values(values) => {
                for row in &values.rows {
                    for expr in &row.content {
                        let cls = self.validate_expr(expr, outer_scopes, None)?;
                        if cls != DataClass::Normal {
                            return self.fail_hidden();
                        }
                    }
                }
                let empty_scope = Scope::default();
                outer_scopes.push(empty_scope);
                let res = self.validate_order_limit_fetch(query, outer_scopes, false, &[], &[]);
                outer_scopes.pop();
                res?;
                Ok(QueryShape { columns: None })
            }
            _ => Err(query_not_allowed(
                "this query form is not allowed on a public database",
            )),
        }
    }

    fn validate_set_expr(
        &mut self,
        set_expr: &SetExpr,
        outer_scopes: &mut Vec<Scope>,
        allow_hidden_projection: bool,
    ) -> Result<QueryShape, Refusal> {
        match set_expr {
            SetExpr::Select(select) => {
                self.validate_select_body(select, None, outer_scopes, allow_hidden_projection)
            }
            SetExpr::SetOperation { left, right, .. } => {
                let left_shape = self.validate_set_expr(left, outer_scopes, false)?;
                let _ = self.validate_set_expr(right, outer_scopes, false)?;
                Ok(left_shape)
            }
            SetExpr::Query(inner) => self.validate_query(inner, outer_scopes, false),
            SetExpr::Values(values) => {
                for row in &values.rows {
                    for expr in &row.content {
                        let cls = self.validate_expr(expr, outer_scopes, None)?;
                        if cls != DataClass::Normal {
                            return self.fail_hidden();
                        }
                    }
                }
                Ok(QueryShape { columns: None })
            }
            _ => Err(query_not_allowed(
                "this query form is not allowed on a public database",
            )),
        }
    }

    fn validate_select_with_outer(
        &mut self,
        select: &Select,
        query: &Query,
        outer_scopes: &mut Vec<Scope>,
        is_top_level: bool,
    ) -> Result<QueryShape, Refusal> {
        self.validate_select_body(select, Some(query), outer_scopes, is_top_level)
    }

    fn validate_select_body(
        &mut self,
        select: &Select,
        outer_query: Option<&Query>,
        outer_scopes: &mut Vec<Scope>,
        is_top_level: bool,
    ) -> Result<QueryShape, Refusal> {
        // Refuse `SELECT ... INTO`, `TOP`, `LATERAL VIEW`, `PREWHERE`, `CLUSTER BY`,
        // `DISTRIBUTE BY`, `SORT BY`, `QUALIFY` and named `WINDOW` definitions.
        if select.into.is_some()
            || select.top.is_some()
            || !select.lateral_views.is_empty()
            || select.prewhere.is_some()
            || !select.cluster_by.is_empty()
            || !select.distribute_by.is_empty()
            || !select.sort_by.is_empty()
            || select.qualify.is_some()
            || !select.named_window.is_empty()
        {
            return Err(query_not_allowed(
                "this SELECT clause is not allowed on a public database",
            ));
        }

        // 1. Build this SELECT's FROM / JOIN lexical scope first (derived tables see outer
        //    scopes only, never sibling FROM items because LATERAL is refused).
        let mut scope = Scope::default();
        let mut deferred_join_checks: Vec<JoinCheck<'_>> = Vec::new();
        for twj in &select.from {
            self.collect_table_with_joins(
                twj,
                outer_scopes,
                &mut scope,
                &mut deferred_join_checks,
            )?;
        }

        outer_scopes.push(scope);
        let result = self.validate_select_in_scope(
            select,
            outer_query,
            outer_scopes,
            &deferred_join_checks,
            is_top_level,
        );
        outer_scopes.pop();
        result
    }

    fn validate_select_in_scope(
        &mut self,
        select: &Select,
        outer_query: Option<&Query>,
        scopes: &mut Vec<Scope>,
        join_checks: &[JoinCheck<'_>],
        is_top_level: bool,
    ) -> Result<QueryShape, Refusal> {
        // 2. Validate JOIN ON / USING expressions in the full FROM scope.
        for jc in join_checks {
            match jc {
                JoinCheck::On(expr) => {
                    let cls = self.validate_expr(expr, scopes, None)?;
                    if cls != DataClass::Normal {
                        return self.fail_hidden();
                    }
                }
                JoinCheck::Using(cols) => {
                    for obj in *cols {
                        let ident = single_ident(obj)?;
                        if is_forbidden_system_column(&ident.value) {
                            return Err(query_not_allowed(
                                "system columns are not allowed in a public database query",
                            ));
                        }
                        if let Some(classes) = self.classes {
                            // `USING (col)` compares the column across joined tables: fail closed
                            // if ANY matching column in scope (or in the public schema) is hidden
                            // or unconfirmed.
                            let cls = self.resolve_unqualified_column(ident, scopes, classes);
                            if cls != DataClass::Normal {
                                return self.fail_hidden();
                            }
                        }
                    }
                }
            }
        }

        // 3. DISTINCT / DISTINCT ON: deduplicating hidden columns leaks record linkage.
        let mut allow_hidden_projection = is_top_level;
        if let Some(distinct) = &select.distinct {
            match distinct {
                // `SELECT ALL` is the default: no deduplication.
                Distinct::All => {}
                Distinct::Distinct => allow_hidden_projection = false,
                Distinct::On(exprs) => {
                    allow_hidden_projection = false;
                    for expr in exprs {
                        let cls = self.validate_expr(expr, scopes, None)?;
                        if cls != DataClass::Normal {
                            return self.fail_hidden();
                        }
                    }
                }
            }
        }

        // 4. Validate SELECT projection list.
        let mut has_wildcard = false;
        let mut item_classes: Vec<DataClass> = Vec::new();
        let mut output_aliases: Vec<(Ident, DataClass)> = Vec::new();
        let mut output_columns: HashSet<String> = HashSet::new();

        for item in &select.projection {
            match item {
                SelectItem::Wildcard(opts) => {
                    if *opts != WildcardAdditionalOptions::default() {
                        return Err(query_not_allowed(
                            "wildcard modifiers (EXCEPT, EXCLUDE, REPLACE, RENAME) are not \
                             allowed on a public database",
                        ));
                    }
                    let cls = scopes
                        .last()
                        .map_or(DataClass::Normal, |s| s.strictest_all(self.classes));
                    if !allow_hidden_projection && cls != DataClass::Normal {
                        return self.fail_hidden();
                    }
                    has_wildcard = true;
                    item_classes.push(cls);
                }
                SelectItem::QualifiedWildcard(kind, opts) => {
                    if *opts != WildcardAdditionalOptions::default() {
                        return Err(query_not_allowed(
                            "wildcard modifiers (EXCEPT, EXCLUDE, REPLACE, RENAME) are not \
                             allowed on a public database",
                        ));
                    }
                    let SelectItemQualifiedWildcardKind::ObjectName(obj) = kind else {
                        return Err(query_not_allowed(
                            "expression wildcards are not allowed on a public database",
                        ));
                    };
                    let qual = single_ident(obj)?;
                    let Some(rel) = self.find_relation_in_scopes(qual, scopes) else {
                        return Err(table_not_public());
                    };
                    let cls = rel.strictest_class(self.classes);
                    if !allow_hidden_projection && cls != DataClass::Normal {
                        return self.fail_hidden();
                    }
                    has_wildcard = true;
                    item_classes.push(cls);
                }
                SelectItem::UnnamedExpr(expr) => {
                    let cls =
                        self.validate_projection_expr(expr, scopes, allow_hidden_projection)?;
                    item_classes.push(cls);
                    if let Some(col_name) = inferred_output_name(self.engine, expr) {
                        output_columns.insert(col_name);
                    }
                }
                SelectItem::ExprWithAliases { .. } => {
                    return Err(query_not_allowed(
                        "this SELECT item form is not allowed on a public database",
                    ));
                }
                SelectItem::ExprWithAlias { expr, alias } => {
                    check_ident_hygiene(alias)?;
                    let cls =
                        self.validate_projection_expr(expr, scopes, allow_hidden_projection)?;
                    item_classes.push(cls);
                    output_aliases.push((alias.clone(), cls));
                    output_columns.insert(norm_ident(self.engine, alias));
                }
            }
        }

        // 5. WHERE clause (output aliases are NOT in scope in WHERE).
        if let Some(selection) = &select.selection {
            let cls = self.validate_expr(selection, scopes, None)?;
            if cls != DataClass::Normal {
                return self.fail_hidden();
            }
        }

        // 6. GROUP BY clause.
        match &select.group_by {
            GroupByExpr::All(_) => {
                return Err(query_not_allowed(
                    "GROUP BY ALL is not allowed in a public database query",
                ));
            }
            GroupByExpr::Expressions(exprs, modifiers) => {
                if !modifiers.is_empty() {
                    return Err(query_not_allowed(
                        "GROUP BY modifiers (ROLLUP, CUBE, WITH TOTALS) are not allowed in a \
                         public database query",
                    ));
                }
                if !exprs.is_empty() {
                    // Any GROUP BY alongside a projected hidden column or wildcard leaks group
                    // structure / linkage (Kimi re-check 5 of V-1b).
                    if self.classes.is_some()
                        && (has_wildcard || item_classes.iter().any(|c| *c != DataClass::Normal))
                    {
                        return self.fail_hidden();
                    }
                    for expr in exprs {
                        if let Some(pos) = positive_ordinal(expr) {
                            self.check_ordinal(pos, has_wildcard, &item_classes)?;
                        } else {
                            let cls = self.validate_expr(expr, scopes, Some(&output_aliases))?;
                            if cls != DataClass::Normal {
                                return self.fail_hidden();
                            }
                        }
                    }
                }
            }
        }

        // 7. HAVING clause.
        if let Some(having) = &select.having {
            let cls = self.validate_expr(having, scopes, Some(&output_aliases))?;
            if cls != DataClass::Normal {
                return self.fail_hidden();
            }
        }

        // 8. Outer ORDER BY / LIMIT / OFFSET / FETCH belonging to this SELECT's Query.
        if let Some(q) = outer_query {
            self.validate_order_limit_fetch(
                q,
                scopes,
                has_wildcard,
                &item_classes,
                &output_aliases,
            )?;
        }

        Ok(QueryShape {
            columns: (!has_wildcard).then_some(output_columns),
        })
    }

    fn validate_order_limit_fetch(
        &mut self,
        query: &Query,
        scopes: &mut Vec<Scope>,
        has_wildcard: bool,
        item_classes: &[DataClass],
        output_aliases: &[(Ident, DataClass)],
    ) -> Result<(), Refusal> {
        if let Some(order_by) = &query.order_by {
            if order_by.interpolate.is_some() {
                return Err(query_not_allowed(
                    "ORDER BY INTERPOLATE is not allowed on a public database",
                ));
            }
            match &order_by.kind {
                OrderByKind::All(_) => {
                    return Err(query_not_allowed(
                        "ORDER BY ALL is not allowed on a public database",
                    ));
                }
                OrderByKind::Expressions(exprs) => {
                    for oe in exprs {
                        if oe.with_fill.is_some() {
                            return Err(query_not_allowed(
                                "ORDER BY WITH FILL is not allowed on a public database",
                            ));
                        }
                        if let Some(pos) = positive_ordinal(&oe.expr) {
                            self.check_ordinal(pos, has_wildcard, item_classes)?;
                        } else {
                            let cls = self.validate_expr(&oe.expr, scopes, Some(output_aliases))?;
                            if cls != DataClass::Normal {
                                return self.fail_hidden();
                            }
                        }
                    }
                }
            }
        }

        if let Some(limit_clause) = &query.limit_clause {
            match limit_clause {
                LimitClause::LimitOffset {
                    limit,
                    offset,
                    limit_by,
                } => {
                    if !limit_by.is_empty() {
                        return Err(query_not_allowed(
                            "LIMIT BY is not allowed on a public database",
                        ));
                    }
                    if let Some(l) = limit {
                        let cls = self.validate_expr(l, scopes, None)?;
                        if cls != DataClass::Normal {
                            return self.fail_hidden();
                        }
                    }
                    if let Some(o) = offset {
                        let cls = self.validate_expr(&o.value, scopes, None)?;
                        if cls != DataClass::Normal {
                            return self.fail_hidden();
                        }
                    }
                }
                LimitClause::OffsetCommaLimit { offset, limit } => {
                    let c1 = self.validate_expr(offset, scopes, None)?;
                    let c2 = self.validate_expr(limit, scopes, None)?;
                    if c1 != DataClass::Normal || c2 != DataClass::Normal {
                        return self.fail_hidden();
                    }
                }
            }
        }

        if let Some(fetch) = &query.fetch
            && let Some(qty) = &fetch.quantity
        {
            let cls = self.validate_expr(qty, scopes, None)?;
            if cls != DataClass::Normal {
                return self.fail_hidden();
            }
        }

        Ok(())
    }

    fn check_ordinal(
        &mut self,
        pos: usize,
        has_wildcard: bool,
        item_classes: &[DataClass],
    ) -> Result<(), Refusal> {
        if self.classes.is_none() {
            return Ok(());
        }
        let ok = !has_wildcard
            && pos
                .checked_sub(1)
                .and_then(|idx| item_classes.get(idx))
                .is_some_and(|c| *c == DataClass::Normal);
        if !ok {
            return self.fail_hidden();
        }
        Ok(())
    }

    fn validate_projection_expr(
        &mut self,
        expr: &Expr,
        scopes: &mut Vec<Scope>,
        allow_hidden_projection: bool,
    ) -> Result<DataClass, Refusal> {
        // Check if this is a plain column reference (`col` or `t.col`) that is NOT a whole-row
        // reference to a table/alias name.
        let is_plain_col = match expr {
            Expr::Identifier(ident) => {
                check_ident_hygiene(ident)?;
                if is_forbidden_system_column(&ident.value) {
                    return Err(query_not_allowed(
                        "system columns are not allowed in a public database query",
                    ));
                }
                let is_whole_row = self.find_relation_in_scopes(ident, scopes).is_some()
                    && self
                        .classes
                        .is_none_or(|c| !self.any_scope_has_column(ident, scopes, c));
                !is_whole_row
            }
            Expr::CompoundIdentifier(parts) if parts.len() == 2 => {
                check_ident_hygiene(&parts[0])?;
                check_ident_hygiene(&parts[1])?;
                if is_forbidden_system_column(&parts[1].value) {
                    return Err(query_not_allowed(
                        "system columns are not allowed in a public database query",
                    ));
                }
                true
            }
            _ => false,
        };

        let cls = self.validate_expr(expr, scopes, None)?;
        if cls != DataClass::Normal && (!is_plain_col || !allow_hidden_projection) {
            return self.fail_hidden();
        }
        Ok(cls)
    }

    fn collect_table_with_joins<'q>(
        &mut self,
        twj: &'q TableWithJoins,
        outer_scopes: &mut Vec<Scope>,
        scope: &mut Scope,
        join_checks: &mut Vec<JoinCheck<'q>>,
    ) -> Result<(), Refusal> {
        self.collect_table_factor(&twj.relation, outer_scopes, scope, join_checks)?;
        for join in &twj.joins {
            if join.global {
                return Err(query_not_allowed(
                    "GLOBAL JOIN is not allowed on a public database",
                ));
            }
            self.collect_table_factor(&join.relation, outer_scopes, scope, join_checks)?;
            let constraint = match &join.join_operator {
                JoinOperator::Join(c)
                | JoinOperator::Inner(c)
                | JoinOperator::Left(c)
                | JoinOperator::LeftOuter(c)
                | JoinOperator::Right(c)
                | JoinOperator::RightOuter(c)
                | JoinOperator::FullOuter(c)
                | JoinOperator::CrossJoin(c) => c,
                _ => {
                    return Err(query_not_allowed(
                        "this JOIN type is not allowed on a public database",
                    ));
                }
            };
            match constraint {
                JoinConstraint::None => {}
                JoinConstraint::On(expr) => join_checks.push(JoinCheck::On(expr)),
                JoinConstraint::Using(cols) => join_checks.push(JoinCheck::Using(cols)),
                JoinConstraint::Natural => {
                    return Err(query_not_allowed(
                        "NATURAL JOIN is not allowed in a public database query; name the join \
                         columns",
                    ));
                }
            }
        }
        Ok(())
    }

    fn collect_table_factor<'q>(
        &mut self,
        factor: &'q TableFactor,
        outer_scopes: &mut Vec<Scope>,
        scope: &mut Scope,
        join_checks: &mut Vec<JoinCheck<'q>>,
    ) -> Result<(), Refusal> {
        match factor {
            TableFactor::Table {
                name,
                alias,
                args,
                with_hints,
                version,
                with_ordinality,
                partitions,
                json_path,
                sample,
                index_hints,
                ..
            } => {
                if args.is_some()
                    || *with_ordinality
                    || version.is_some()
                    || json_path.is_some()
                    || sample.is_some()
                    || !with_hints.is_empty()
                    || !partitions.is_empty()
                    || !index_hints.is_empty()
                {
                    return Err(query_not_allowed(
                        "table-valued functions and table modifiers are not allowed in a public \
                         database query",
                    ));
                }
                let ident = single_ident(name)?;
                let Some(canonical) =
                    resolve_allowed_table(self.engine, ident, self.allowed_tables)
                else {
                    return Err(table_not_public());
                };
                self.record_table(canonical)?;
                let (exposed, opaque_class) =
                    self.resolve_table_alias(canonical, alias.as_ref())?;
                scope.push_relation(ScopeRelation::Base {
                    exposed,
                    table: canonical.to_string(),
                    opaque_class,
                })
            }
            TableFactor::Derived {
                lateral,
                subquery,
                alias,
                ..
            } => {
                if *lateral {
                    return Err(query_not_allowed(
                        "LATERAL is not allowed in a public database query",
                    ));
                }
                let shape = self.validate_query(subquery, outer_scopes, false)?;
                let Some(alias) = alias else {
                    return Err(query_not_allowed(
                        "every subquery in FROM must have an alias on a public database",
                    ));
                };
                check_ident_hygiene(&alias.name)?;
                self.check_alias_not_shadowing_table(&alias.name, None)?;
                let exposed = norm_ident(self.engine, &alias.name);
                let columns = if !alias.columns.is_empty() {
                    Some(
                        alias
                            .columns
                            .iter()
                            .map(|c| {
                                check_ident_hygiene(&c.name)?;
                                Ok(norm_ident(self.engine, &c.name))
                            })
                            .collect::<Result<HashSet<String>, Refusal>>()?,
                    )
                } else {
                    shape.columns
                };
                scope.push_relation(ScopeRelation::Derived { exposed, columns })
            }
            TableFactor::NestedJoin {
                table_with_joins,
                alias,
            } => {
                if alias.is_some() {
                    return Err(query_not_allowed(
                        "aliased parenthesized joins are not allowed on a public database",
                    ));
                }
                self.collect_table_with_joins(table_with_joins, outer_scopes, scope, join_checks)
            }
            _ => Err(query_not_allowed(
                "only plain tables, views and subqueries run on a public database",
            )),
        }
    }

    fn resolve_table_alias(
        &mut self,
        canonical_table: &str,
        alias: Option<&TableAlias>,
    ) -> Result<(String, Option<DataClass>), Refusal> {
        let Some(alias) = alias else {
            let exposed = match self.engine {
                EngineKind::Sqlite => canonical_table.to_ascii_lowercase(),
                EngineKind::Postgres => canonical_table.to_string(),
            };
            return Ok((exposed, None));
        };
        check_ident_hygiene(&alias.name)?;
        self.check_alias_not_shadowing_table(&alias.name, Some(canonical_table))?;
        let exposed = norm_ident(self.engine, &alias.name);
        let opaque_class = if !alias.columns.is_empty() {
            for col in &alias.columns {
                check_ident_hygiene(&col.name)?;
            }
            Some(self.classes.map_or(DataClass::Normal, |c| {
                c.strictest_table_class(canonical_table)
            }))
        } else {
            None
        };
        Ok((exposed, opaque_class))
    }

    /// Refuses an alias that bears the name of another table in the database (Kimi re-check 3 of
    /// V-1b: `select people.id from orders as people`).
    fn check_alias_not_shadowing_table(
        &mut self,
        alias: &Ident,
        own_table: Option<&str>,
    ) -> Result<(), Refusal> {
        let Some(map) = self.all_tables.or(self.classes) else {
            return Ok(());
        };
        if let Some(existing) =
            map.resolve_table(self.engine, &alias.value, alias.quote_style.is_some())
            && own_table != Some(existing)
        {
            return self.fail_hidden::<()>();
        }
        Ok(())
    }

    fn find_relation_in_scopes<'s>(
        &self,
        name: &Ident,
        scopes: &'s [Scope],
    ) -> Option<&'s ScopeRelation> {
        for scope in scopes.iter().rev() {
            if let Some(rel) = scope.find_relation(self.engine, name) {
                return Some(rel);
            }
        }
        None
    }

    fn any_scope_has_column(&self, col: &Ident, scopes: &[Scope], classes: &ClassMap) -> bool {
        for scope in scopes.iter().rev() {
            for rel in &scope.relations {
                if rel.column_class(self.engine, col, classes).is_some() {
                    return true;
                }
            }
        }
        false
    }

    /// Resolves an unqualified column name in `scopes` (plus `classes.strictest_column_by_name`
    /// defense-in-depth). Fails closed to `DataClass::Personal` if unresolved.
    fn resolve_unqualified_column(
        &self,
        ident: &Ident,
        scopes: &[Scope],
        classes: &ClassMap,
    ) -> DataClass {
        let mut found: Option<DataClass> = None;
        for scope in scopes.iter().rev() {
            let mut scope_match: Option<DataClass> = None;
            for rel in &scope.relations {
                if let Some(cls) = rel.column_class(self.engine, ident, classes) {
                    scope_match = Some(scope_match.map_or(cls, |prev| stricter(prev, cls)));
                }
            }
            if let Some(cls) = scope_match {
                found = Some(cls);
                break;
            }
        }
        let Some(mut cls) = found else {
            // Unresolved name: fail closed.
            return DataClass::Personal;
        };
        // Defense in depth: on Postgres an unquoted name folds to lower case, while a quoted
        // mixed-case column might coexist; take the strictest class matching the name.
        if let Some(by_name) =
            classes.strictest_column_by_name(self.engine, &ident.value, ident.quote_style.is_some())
        {
            cls = stricter(cls, by_name);
        }
        cls
    }

    /// Resolves an expression in `scopes` (with optional `output_aliases` for `GROUP BY`, `HAVING`
    /// and `ORDER BY`), returning the strictest [`DataClass`] of all columns the expression touches.
    fn validate_expr(
        &mut self,
        expr: &Expr,
        scopes: &mut Vec<Scope>,
        output_aliases: Option<&[(Ident, DataClass)]>,
    ) -> Result<DataClass, Refusal> {
        match expr {
            Expr::Identifier(ident) => {
                check_ident_hygiene(ident)?;
                if is_forbidden_system_column(&ident.value) {
                    return Err(query_not_allowed(
                        "system columns are not allowed in a public database query",
                    ));
                }
                let Some(classes) = self.classes else {
                    return Ok(DataClass::Normal);
                };

                // Whole-row reference to a table or alias (`to_json(p)`, `row_to_json(people)`):
                // counts as the strictest class of ALL columns of that relation.
                let whole_row = self
                    .find_relation_in_scopes(ident, scopes)
                    .map(|rel| rel.strictest_class(Some(classes)));

                // Output alias resolution (in ORDER BY / GROUP BY / HAVING). If the alias also
                // matches an input column of any visible relation (e.g. `SELECT count(*) AS email
                // ... GROUP BY email`), Postgres resolves to the input column, so take the
                // stricter of the two (Kimi review of V-1b, finding 2).
                if let Some(aliases) = output_aliases
                    && let Some((_, alias_cls)) = aliases
                        .iter()
                        .find(|(a, _)| idents_match(self.engine, a, ident))
                {
                    let mut cls = *alias_cls;
                    if self.any_scope_has_column(ident, scopes, classes) {
                        cls =
                            stricter(cls, self.resolve_unqualified_column(ident, scopes, classes));
                    }
                    if let Some(wr) = whole_row {
                        cls = stricter(cls, wr);
                    }
                    return Ok(cls);
                }

                if self.any_scope_has_column(ident, scopes, classes) {
                    let col_cls = self.resolve_unqualified_column(ident, scopes, classes);
                    return Ok(whole_row.map_or(col_cls, |wr| stricter(col_cls, wr)));
                }
                if let Some(wr) = whole_row {
                    return Ok(wr);
                }
                // Unknown identifier in an expression: fail closed.
                Ok(DataClass::Personal)
            }
            Expr::CompoundIdentifier(parts) => {
                if parts.len() != 2 {
                    return Err(table_not_public());
                }
                let qual = &parts[0];
                let col = &parts[1];
                check_ident_hygiene(qual)?;
                check_ident_hygiene(col)?;
                if is_forbidden_system_column(&col.value) {
                    return Err(query_not_allowed(
                        "system columns are not allowed in a public database query",
                    ));
                }
                let Some(rel) = self.find_relation_in_scopes(qual, scopes) else {
                    return Err(table_not_public());
                };
                let Some(classes) = self.classes else {
                    return Ok(DataClass::Normal);
                };
                let cls = rel
                    .column_class(self.engine, col, classes)
                    .unwrap_or(DataClass::Personal);
                Ok(cls)
            }
            Expr::Value(_) => Ok(DataClass::Normal),
            Expr::TypedString(ts) => {
                self.check_type(&ts.data_type)?;
                Ok(DataClass::Normal)
            }
            Expr::UnaryOp { expr, .. }
            | Expr::Nested(expr)
            | Expr::IsNull(expr)
            | Expr::IsNotNull(expr)
            | Expr::IsTrue(expr)
            | Expr::IsNotTrue(expr)
            | Expr::IsFalse(expr)
            | Expr::IsNotFalse(expr)
            | Expr::IsUnknown(expr)
            | Expr::IsNotUnknown(expr)
            | Expr::Ceil { expr, .. }
            | Expr::Floor { expr, .. }
            | Expr::Collate { expr, .. }
            | Expr::Extract { expr, .. } => self.validate_expr(expr, scopes, output_aliases),
            Expr::BinaryOp { left, right, .. }
            | Expr::IsDistinctFrom(left, right)
            | Expr::IsNotDistinctFrom(left, right)
            | Expr::AnyOp { left, right, .. }
            | Expr::AllOp { left, right, .. } => {
                let l = self.validate_expr(left, scopes, output_aliases)?;
                let r = self.validate_expr(right, scopes, output_aliases)?;
                Ok(stricter(l, r))
            }
            Expr::Between {
                expr, low, high, ..
            } => {
                let c1 = self.validate_expr(expr, scopes, output_aliases)?;
                let c2 = self.validate_expr(low, scopes, output_aliases)?;
                let c3 = self.validate_expr(high, scopes, output_aliases)?;
                Ok(stricter(stricter(c1, c2), c3))
            }
            Expr::InList { expr, list, .. } => {
                let mut cls = self.validate_expr(expr, scopes, output_aliases)?;
                for item in list {
                    cls = stricter(cls, self.validate_expr(item, scopes, output_aliases)?);
                }
                Ok(cls)
            }
            Expr::Like {
                expr,
                pattern,
                escape_char,
                ..
            }
            | Expr::ILike {
                expr,
                pattern,
                escape_char,
                ..
            }
            | Expr::SimilarTo {
                expr,
                pattern,
                escape_char,
                ..
            } => {
                let c1 = self.validate_expr(expr, scopes, output_aliases)?;
                let c2 = self.validate_expr(pattern, scopes, output_aliases)?;
                let mut cls = stricter(c1, c2);
                // The ESCAPE expression is an input too (Kimi review of PUBQ-2, finding 1):
                // `'a' like 'aa' escape substr(token, 1, 1)` is an oracle on `token`.
                if let Some(esc) = escape_char {
                    cls = stricter(cls, self.validate_expr(esc, scopes, output_aliases)?);
                }
                Ok(cls)
            }
            Expr::Cast {
                expr, data_type, ..
            } => {
                self.check_type(data_type)?;
                self.validate_expr(expr, scopes, output_aliases)
            }
            Expr::Trim {
                expr,
                trim_what,
                trim_characters,
                ..
            } => {
                let mut cls = self.validate_expr(expr, scopes, output_aliases)?;
                if let Some(w) = trim_what {
                    cls = stricter(cls, self.validate_expr(w, scopes, output_aliases)?);
                }
                if let Some(chars) = trim_characters {
                    for c in chars {
                        cls = stricter(cls, self.validate_expr(c, scopes, output_aliases)?);
                    }
                }
                Ok(cls)
            }
            Expr::Substring {
                expr,
                substring_from,
                substring_for,
                ..
            } => {
                let mut cls = self.validate_expr(expr, scopes, output_aliases)?;
                if let Some(f) = substring_from {
                    cls = stricter(cls, self.validate_expr(f, scopes, output_aliases)?);
                }
                if let Some(l) = substring_for {
                    cls = stricter(cls, self.validate_expr(l, scopes, output_aliases)?);
                }
                Ok(cls)
            }
            Expr::Position { expr, r#in } => {
                let c1 = self.validate_expr(expr, scopes, output_aliases)?;
                let c2 = self.validate_expr(r#in, scopes, output_aliases)?;
                Ok(stricter(c1, c2))
            }
            Expr::Overlay {
                expr,
                overlay_what,
                overlay_from,
                overlay_for,
            } => {
                let mut cls = self.validate_expr(expr, scopes, output_aliases)?;
                cls = stricter(
                    cls,
                    self.validate_expr(overlay_what, scopes, output_aliases)?,
                );
                cls = stricter(
                    cls,
                    self.validate_expr(overlay_from, scopes, output_aliases)?,
                );
                if let Some(f) = overlay_for {
                    cls = stricter(cls, self.validate_expr(f, scopes, output_aliases)?);
                }
                Ok(cls)
            }
            Expr::Case {
                operand,
                conditions,
                else_result,
                ..
            } => {
                let mut cls = DataClass::Normal;
                if let Some(op) = operand {
                    cls = stricter(cls, self.validate_expr(op, scopes, output_aliases)?);
                }
                for cw in conditions {
                    cls = stricter(
                        cls,
                        self.validate_expr(&cw.condition, scopes, output_aliases)?,
                    );
                    cls = stricter(cls, self.validate_expr(&cw.result, scopes, output_aliases)?);
                }
                if let Some(el) = else_result {
                    cls = stricter(cls, self.validate_expr(el, scopes, output_aliases)?);
                }
                Ok(cls)
            }
            Expr::Subquery(subquery) => {
                self.validate_query(subquery, scopes, false)?;
                Ok(DataClass::Normal)
            }
            Expr::Exists { subquery, .. } => {
                self.validate_query(subquery, scopes, false)?;
                Ok(DataClass::Normal)
            }
            Expr::InSubquery { expr, subquery, .. } => {
                let c1 = self.validate_expr(expr, scopes, output_aliases)?;
                self.validate_query(subquery, scopes, false)?;
                Ok(c1)
            }
            Expr::Tuple(exprs) => {
                let mut cls = DataClass::Normal;
                for e in exprs {
                    cls = stricter(cls, self.validate_expr(e, scopes, output_aliases)?);
                }
                Ok(cls)
            }
            Expr::Interval(interval) => self.validate_expr(&interval.value, scopes, output_aliases),
            Expr::JsonAccess { value, path } => {
                let mut cls = self.validate_expr(value, scopes, output_aliases)?;
                for elem in &path.path {
                    if let JsonPathElem::Bracket { key } = elem {
                        cls = stricter(cls, self.validate_expr(key, scopes, output_aliases)?);
                    }
                }
                Ok(cls)
            }
            Expr::Function(func) => self.validate_function(func, scopes, output_aliases),
            // Explicitly fail closed on ROLLUP, CUBE, GROUPING SETS, composite field access,
            // lambdas, maps, structs and any other exotic AST expression.
            Expr::Rollup(_) | Expr::Cube(_) | Expr::GroupingSets(_) => Err(query_not_allowed(
                "ROLLUP, CUBE and GROUPING SETS are not allowed in a public database query",
            )),
            _ => Err(query_not_allowed(
                "this expression form is not allowed in a public database query",
            )),
        }
    }

    fn validate_function(
        &mut self,
        func: &sqlparser::ast::Function,
        scopes: &mut Vec<Scope>,
        output_aliases: Option<&[(Ident, DataClass)]>,
    ) -> Result<DataClass, Refusal> {
        // Functions must be unqualified (no `pg_catalog.foo(...)`, `ruum_mask.foo(...)`, etc.).
        let fn_ident = single_ident(&func.name).map_err(|_| {
            query_not_allowed("schema-qualified functions are not allowed on a public database")
        })?;
        let fn_lower = fn_ident.value.to_ascii_lowercase();
        let is_count = fn_lower == "count";
        // The SQLite dialect reads `ROLLUP(...)`, `CUBE(...)` and `GROUPING(...)` as plain
        // function calls (the Postgres dialect has AST nodes for them): refuse them by name too.
        if matches!(fn_lower.as_str(), "rollup" | "cube" | "grouping") {
            return Err(query_not_allowed(
                "ROLLUP, CUBE and GROUPING SETS are not allowed in a public database query",
            ));
        }
        // Only the functions on the list run (card CORE-3, T-258), also as an aggregate or a
        // window function. The name goes back as typed: it comes from the caller's statement.
        if !public_functions::is_allowed(self.engine, &norm_ident(self.engine, fn_ident)) {
            return Err(query_not_allowed(format!(
                "the function {} is not available in a public database query",
                fn_ident.value
            )));
        }
        if !matches!(func.parameters, FunctionArguments::None) {
            return Err(query_not_allowed(
                "parametric function calls are not allowed on a public database",
            ));
        }
        // A call without parentheses is an SQL keyword function. The Postgres dialect reads
        // `USER`, `CURRENT_USER`, `SESSION_USER` and `CURRENT_CATALOG` this way, and they name
        // the request role or the database (review of PUBQ-2, finding 3). Only the date and time
        // keywords are allowed.
        if matches!(func.args, FunctionArguments::None)
            && !matches!(
                fn_lower.as_str(),
                "current_date"
                    | "current_time"
                    | "current_timestamp"
                    | "localtime"
                    | "localtimestamp"
            )
        {
            return Err(query_not_allowed(
                "system catalogs and metadata functions are not visible on a public database",
            ));
        }

        let mut cls = DataClass::Normal;
        match &func.args {
            FunctionArguments::None => {}
            FunctionArguments::Subquery(q) => {
                self.validate_query(q, scopes, false)?;
            }
            FunctionArguments::List(list) => {
                for arg in &list.args {
                    let arg_expr = match arg {
                        FunctionArg::Unnamed(e)
                        | FunctionArg::Named { arg: e, .. }
                        | FunctionArg::ExprNamed { arg: e, .. } => e,
                    };
                    if let FunctionArg::ExprNamed { name, .. } = arg {
                        cls = stricter(cls, self.validate_expr(name, scopes, output_aliases)?);
                    }
                    match arg_expr {
                        FunctionArgExpr::Expr(e) => {
                            cls = stricter(cls, self.validate_expr(e, scopes, output_aliases)?);
                        }
                        FunctionArgExpr::Wildcard => {
                            if !is_count {
                                let wc = scopes
                                    .last()
                                    .map_or(DataClass::Normal, |s| s.strictest_all(self.classes));
                                cls = stricter(cls, wc);
                            }
                        }
                        FunctionArgExpr::WildcardWithOptions(_) => {
                            return Err(query_not_allowed(
                                "wildcard modifiers are not allowed on a public database",
                            ));
                        }
                        FunctionArgExpr::QualifiedWildcard(obj) => {
                            let qual = single_ident(obj)?;
                            let Some(rel) = self.find_relation_in_scopes(qual, scopes) else {
                                return Err(table_not_public());
                            };
                            cls = stricter(cls, rel.strictest_class(self.classes));
                        }
                    }
                }
                for clause in &list.clauses {
                    match clause {
                        FunctionArgumentClause::OrderBy(exprs) => {
                            for oe in exprs {
                                cls = stricter(
                                    cls,
                                    self.validate_expr(&oe.expr, scopes, output_aliases)?,
                                );
                            }
                        }
                        FunctionArgumentClause::IgnoreOrRespectNulls(_) => {}
                        _ => {
                            return Err(query_not_allowed(
                                "this function argument clause is not allowed on a public database",
                            ));
                        }
                    }
                }
            }
        }

        if let Some(filter) = &func.filter {
            cls = stricter(cls, self.validate_expr(filter, scopes, output_aliases)?);
        }

        for oe in &func.within_group {
            cls = stricter(cls, self.validate_expr(&oe.expr, scopes, output_aliases)?);
        }

        if let Some(over) = &func.over {
            match over {
                WindowType::WindowSpec(spec) => {
                    if spec.window_name.is_some() {
                        return Err(query_not_allowed(
                            "named windows are not allowed on a public database",
                        ));
                    }
                    for p in &spec.partition_by {
                        cls = stricter(cls, self.validate_expr(p, scopes, output_aliases)?);
                    }
                    for oe in &spec.order_by {
                        cls = stricter(cls, self.validate_expr(&oe.expr, scopes, output_aliases)?);
                    }
                    // The frame bounds are expressions too (Kimi re-check of PUBQ-2):
                    // `rows between (select count(*) from private_notes) preceding ...` would
                    // read an unpublished table, and a bound over a hidden column is an oracle.
                    if let Some(frame) = &spec.window_frame {
                        for bound in std::iter::once(&frame.start_bound).chain(&frame.end_bound) {
                            if let WindowFrameBound::Preceding(Some(e))
                            | WindowFrameBound::Following(Some(e)) = bound
                            {
                                cls = stricter(cls, self.validate_expr(e, scopes, output_aliases)?);
                            }
                        }
                    }
                }
                WindowType::NamedWindow(_) => {
                    return Err(query_not_allowed(
                        "named windows are not allowed on a public database",
                    ));
                }
            }
        }

        Ok(cls)
    }

    fn fail_hidden<T>(&mut self) -> Result<T, Refusal> {
        self.hidden_violation = true;
        Err(hidden_not_queryable())
    }
}

enum JoinCheck<'q> {
    On(&'q Expr),
    Using(&'q [ObjectName]),
}

/// If `expr` is a plain positive integer literal (`ORDER BY 2`, `GROUP BY 1`), returns its 1-based
/// position.
fn positive_ordinal(expr: &Expr) -> Option<usize> {
    if let Expr::Value(val) = expr
        && let Value::Number(s, _) = &val.value
        && !s.contains('.')
    {
        return s.parse::<usize>().ok().filter(|&n| n > 0);
    }
    None
}

/// Infers the default exposed output column name of an unaliased select item (for derived table
/// scopes).
fn inferred_output_name(engine: EngineKind, expr: &Expr) -> Option<String> {
    match expr {
        Expr::Identifier(ident) => Some(norm_ident(engine, ident)),
        Expr::CompoundIdentifier(parts) => parts.last().map(|i| norm_ident(engine, i)),
        _ => None,
    }
}

/// Phase 1 (structural and public-schema allow-list check) using `sqlparser` AST on a large-stack
/// thread. Called by [`super::rules::check_public_query`].
pub fn check_public_structure(
    engine: EngineKind,
    sql: &str,
    allowed_tables: &HashSet<String>,
) -> Result<(), Refusal> {
    let sql = sql.to_string();
    let allowed = allowed_tables.clone();
    run_on_large_stack("ruum-sql-public-ast", move || {
        check_public_structure_here(engine, &sql, &allowed)
    })
    .unwrap_or_else(|| Err(unparsed()))
}

/// Checks a pre-parsed `Statement` on the current thread (used by `rules::check_public_query_here`
/// which already runs on a 64 MiB stack thread).
pub(super) fn check_public_statement(
    engine: EngineKind,
    statement: &Statement,
    allowed_tables: &HashSet<String>,
) -> Result<(), Refusal> {
    let mut validator = Validator {
        engine,
        allowed_tables,
        classes: None,
        all_tables: None,
        referenced_tables: BTreeSet::new(),
        hidden_violation: false,
    };
    validator.validate_root_statement(statement)
}

fn check_public_structure_here(
    engine: EngineKind,
    sql: &str,
    allowed_tables: &HashSet<String>,
) -> Result<(), Refusal> {
    let parsed = super::rules::parse_sql(engine, sql)?;
    let [statement] = parsed.as_slice() else {
        return Err(Refusal {
            code: RefusalCode::ValidationFailed,
            message: "send one statement per call".into(),
            hint: Some("/sql: send one SQL statement".into()),
        });
    };
    check_public_statement(engine, statement, allowed_tables)
}

/// Phase 2 (scoped AST hidden-column and referenced-table check) on a large-stack thread.
///
/// Runs the full scoped AST validator with `public_classes` (the classes of tables in
/// `allowed_tables`) and `all_classes` (all tables of the database, for cross-table alias
/// shadowing checks).
///
/// Returns `Ok(PublicAstOutcome)` with `uses_hidden = true` whenever any hidden column is
/// referenced outside plain top-level `SELECT` projections (or when the query fails any scoped
/// rule; fail closed).
pub fn check_public_hidden_columns(
    engine: EngineKind,
    sql: &str,
    allowed_tables: &HashSet<String>,
    public_classes: &ClassMap,
    all_classes: &ClassMap,
) -> PublicAstOutcome {
    let sql = sql.to_string();
    let allowed = allowed_tables.clone();
    let pub_map = public_classes.clone();
    let all_map = all_classes.clone();
    run_on_large_stack("ruum-sql-public-privacy", move || {
        check_public_hidden_columns_here(engine, &sql, &allowed, &pub_map, &all_map)
    })
    .unwrap_or(PublicAstOutcome {
        uses_hidden: true,
        referenced_tables: BTreeSet::new(),
    })
}

fn check_public_hidden_columns_here(
    engine: EngineKind,
    sql: &str,
    allowed_tables: &HashSet<String>,
    public_classes: &ClassMap,
    all_classes: &ClassMap,
) -> PublicAstOutcome {
    let Ok(parsed) = super::rules::parse_sql(engine, sql) else {
        return PublicAstOutcome {
            uses_hidden: true,
            referenced_tables: BTreeSet::new(),
        };
    };
    let [statement] = parsed.as_slice() else {
        return PublicAstOutcome {
            uses_hidden: true,
            referenced_tables: BTreeSet::new(),
        };
    };
    let mut validator = Validator {
        engine,
        allowed_tables,
        classes: Some(public_classes),
        all_tables: Some(all_classes),
        referenced_tables: BTreeSet::new(),
        hidden_violation: false,
    };
    match validator.validate_root_statement(statement) {
        Ok(()) => PublicAstOutcome {
            uses_hidden: validator.hidden_violation,
            referenced_tables: validator.referenced_tables,
        },
        Err(_) => PublicAstOutcome {
            // Fail closed on any structural or privacy refusal.
            uses_hidden: true,
            referenced_tables: validator.referenced_tables,
        },
    }
}

/// Convenience wrapper for `Footprint::public_query_uses_hidden_column`: treats all tables in
/// `tables` as allowed and returns `true` if any hidden column is used outside plain top-level
/// `SELECT` projections.
pub fn uses_hidden_column_ast(engine: EngineKind, sql: &str, tables: &ClassMap) -> bool {
    let allowed: HashSet<String> = tables.table_names().map(str::to_string).collect();
    check_public_hidden_columns(engine, sql, &allowed, tables, tables).uses_hidden
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_map() -> ClassMap {
        let mut m = ClassMap::default();
        m.add("plants", "id", DataClass::Normal);
        m.add("plants", "latin_name", DataClass::Normal);
        m.add("plants", "species_id", DataClass::Normal);
        m.add("plants", "created_at", DataClass::Normal);
        m.add("species", "id", DataClass::Normal);
        m.add("species", "name", DataClass::Normal);
        m.add("people", "id", DataClass::Normal);
        m.add("people", "score", DataClass::Normal);
        m.add("people", "email", DataClass::Personal);
        m.add("people", "token", DataClass::Secret);
        m.add("orders", "id", DataClass::Normal);
        m.add("orders", "label", DataClass::Normal);
        m.add("private_notes", "id", DataClass::Normal);
        m.add("private_notes", "body", DataClass::Personal);
        m
    }

    fn allowed_public() -> HashSet<String> {
        ["plants", "species", "people", "orders"]
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    /// T-249: queries that try to escape the public schema in many forms are refused by the AST
    /// validator on BOTH Postgres and SQLite.
    #[test]
    fn ast_blocks_public_schema_escapes_on_postgres_and_sqlite() {
        let allowed = allowed_public();
        let escapes = [
            // Direct non-public table
            "select * from private_notes",
            // Comma join / explicit join / nested join with non-public table
            "select * from plants, private_notes",
            "select * from plants join private_notes on plants.id = private_notes.id",
            "select * from (plants join private_notes on plants.id = private_notes.id)",
            // Subquery in WHERE / IN / EXISTS / scalar SELECT / HAVING / ORDER BY / LIMIT / ON
            "select id from plants where id in (select id from private_notes)",
            "select id from plants where exists (select 1 from private_notes)",
            "select (select count(*) from private_notes) from plants",
            "select id from plants group by id having (select count(*) from private_notes) > 0",
            "select id from plants order by (select count(*) from private_notes)",
            "select id from plants limit (select count(*) from private_notes)",
            "select p.id from plants p join species s on p.species_id = (select max(id) from private_notes)",
            // Derived table escaping public schema
            "select * from (select id from private_notes) sub",
            "select * from (select id from (select id from private_notes) a) b",
            // Set operations escaping public schema
            "select id from plants union select id from private_notes",
            "select id from plants union all select id from private_notes",
            "select id from plants intersect select id from private_notes",
            "select id from plants except select id from private_notes",
            // Schema-qualified / 3-part names (public., main., temp., pg_catalog., information_schema.)
            "select * from public.plants",
            "select * from main.plants",
            "select * from temp.plants",
            "select * from other_schema.plants",
            "select * from db.public.plants",
            "select * from pg_catalog.pg_class",
            "select * from information_schema.tables",
            "select * from pg_class",
            "select * from sqlite_master",
            "select * from sqlite_schema",
            "select * from sqlite_temp_master",
            "select * from ruum_masked.plants",
            // CTEs (regular, recursive, nested)
            "with x as (select id from plants) select id from x",
            "with x as (select id from private_notes) select id from x",
            "with recursive r(n) as (select 1 union all select n + 1 from r where n < 5) select n from r",
            "select * from (with private_notes as (select 1 as id) select id from private_notes) x",
            // Table-valued functions and metadata functions
            "select * from generate_series(1, 10)",
            "select * from pragma_table_info('plants')",
            "select * from json_each('[1, 2, 3]')",
            "select pg_catalog.version()",
            "select current_user",
            "select to_regclass('private_notes')",
            "select 'private_notes'::regclass",
            "select table_to_xml('private_notes', true, false, '')",
            // Locking, LATERAL, NATURAL JOIN, ROLLUP/CUBE/GROUPING SETS, EXPLAIN, DML, DDL
            "select * from plants for update",
            "select * from plants for share",
            "select * from plants cross join lateral (select id from species) s",
            "select * from plants natural join species",
            // Window frame bounds (Kimi re-check of PUBQ-2).
            "select count(*) over (rows between (select count(*) from private_notes) preceding and current row) from plants",
            "select count(*) over (order by id rows between current row and (select max(id) from private_notes) following) from plants",
            "select count(*) over (rows (select count(*) from private_notes) preceding) from plants",
            "select id, count(*) from plants group by rollup(id)",
            "select id, count(*) from plants group by cube(id)",
            "select id, count(*) from plants group by grouping sets ((id), ())",
            "select id, count(*) from plants group by all",
            "select id from plants order by all",
            "explain select * from plants",
            "select * into leaked from plants",
            "delete from plants",
            "insert into plants (id) values (1)",
            "update plants set latin_name = 'x'",
            "drop table plants",
            // System columns / SQLite rowid
            "select ctid from plants",
            "select tableoid from plants",
            "select rowid from plants",
            "select _rowid_ from plants",
            // Multiple statements
            "select id from plants; select id from private_notes",
            // Review of PUBQ-2: Postgres 16 `system_user`, the lexers on comments and quoting.
            "select system_user",
            "select system_user from plants",
            "select id from plants /* /* */ , private_notes",
            "select id from plants where latin_name = $$a$$ union select id from private_notes",
            "select $$ $$, id from private_notes",
            "select * from 'private_notes'",
        ];

        for engine in [EngineKind::Postgres, EngineKind::Sqlite] {
            for sql in &escapes {
                assert!(
                    check_public_structure(engine, sql, &allowed).is_err(),
                    "expected refused on {engine:?}: {sql}"
                );
            }
        }
        // Postgres keyword functions without parentheses (review of PUBQ-2, finding 3): the
        // Postgres dialect reads them as calls; on SQLite `user` is an ordinary column name.
        for sql in [
            "select user",
            "select user from plants",
            "select id from plants where user = 'x'",
            "select session_user",
            "select current_catalog",
        ] {
            assert!(
                check_public_structure(EngineKind::Postgres, sql, &allowed).is_err(),
                "expected refused on Postgres: {sql}"
            );
        }
        for sql in [
            "select current_date, id from plants",
            "select current_timestamp, id from plants",
            "select localtimestamp, id from plants",
        ] {
            for engine in [EngineKind::Postgres, EngineKind::Sqlite] {
                assert!(
                    check_public_structure(engine, sql, &allowed).is_ok(),
                    "expected allowed on {engine:?}: {sql}"
                );
            }
        }
        // SQLite has no nested comments: the comment ends at the first `*/`, so the rest is
        // read (and refused). Postgres nests them, so there the whole tail is a comment.
        assert!(
            check_public_structure(
                EngineKind::Sqlite,
                "select id from plants /* /* */ , private_notes */",
                &allowed
            )
            .is_err()
        );
        // SQLite-specific escapes: PRAGMA, ATTACH, bracket/backtick quoting of non-public table.
        for sql in [
            "pragma table_info('plants')",
            "attach database ':memory:' as aux",
            "select * from [private_notes]",
            "select * from `private_notes`",
            "select * from \"PRIVATE_NOTES\"",
        ] {
            assert!(
                check_public_structure(EngineKind::Sqlite, sql, &allowed).is_err(),
                "expected refused on SQLite: {sql}"
            );
        }
        // SQLite case-insensitive match for allowed table works with all quoting styles.
        for sql in [
            "select id from PLANTS",
            "select id from \"PLANTS\"",
            "select id from [Plants]",
            "select id from `plants`",
        ] {
            assert!(
                check_public_structure(EngineKind::Sqlite, sql, &allowed).is_ok(),
                "expected allowed on SQLite: {sql}"
            );
        }
        // Postgres quoted wrong case for allowed table is refused.
        assert!(
            check_public_structure(EngineKind::Postgres, "select id from \"PLANTS\"", &allowed)
                .is_err()
        );
    }

    /// Deep review 1, SQL-7: a cast to a row type names a table that is not public and shows its
    /// columns.
    #[test]
    fn casts_go_to_listed_types_only_on_postgres() {
        let allowed = allowed_public();
        let check = |sql: &str| check_public_structure(EngineKind::Postgres, sql, &allowed);
        for sql in [
            "select null::private_notes",
            "select cast(null as private_notes)",
            "select '(,)'::\"private_notes\"",
            "select null::private_notes[]",
            "select to_json('(,)'::private_notes)",
            "select to_json('(,)'::plants)",
            "select null::public.private_notes",
            "select null::\"date time\"",
            "select null::datetime",
            // A word of a type name alone is the name of a table.
            "select null::year",
            "select null::zone",
            "select null::double",
            "select null::linestring",
            "select 'x'::regclass",
        ] {
            assert!(check(sql).is_err(), "expected refused: {sql}");
        }
        for sql in [
            "select id::text, id::bigint, id::numeric(10, 2) from plants",
            "select created_at::date, created_at::timestamptz from plants",
            "select cast(created_at as timestamp with time zone) from plants",
            "select cast(id as double precision), cast(id as character varying(20)) from plants",
            "select '{1,2}'::int[], '{}'::jsonb, date '2026-01-02' from plants",
            "select interval '1 day'",
            "select null::uuid, 'POINT(1 2)'::geometry",
        ] {
            assert!(check(sql).is_ok(), "expected allowed: {sql}");
        }
        // A private table with the name of an extension's type.
        let mut m = test_map();
        let sql = "select id, null::geometry from plants";
        let hidden = |m: &ClassMap| {
            let public = m.only(&allowed, EngineKind::Postgres);
            check_public_hidden_columns(EngineKind::Postgres, sql, &allowed, &public, m).uses_hidden
        };
        assert!(!hidden(&m));
        m.add("geometry", "note", DataClass::Normal);
        assert!(hidden(&m));
    }

    /// Card CORE-3, T-258: a public query calls only the functions on the engine's list; every
    /// other name is refused on both engines, wherever the call stands.
    #[test]
    fn only_listed_functions_run_on_postgres_and_sqlite() {
        let allowed = allowed_public();
        let check = |engine, sql: &str| check_public_structure(engine, sql, &allowed);
        let (pg, lite) = (EngineKind::Postgres, EngineKind::Sqlite);
        for sql in [
            "select count(*), max(id), LOWER(min(latin_name)) from plants",
            "select coalesce(latin_name, ''), nullif(id, 0), round(id) from plants",
            "select row_number() over (order by id) from plants",
            "select id from plants where upper(substr(latin_name, 1, 1)) = 'A' order by lower(latin_name)",
        ] {
            for engine in [pg, lite] {
                assert!(
                    check(engine, sql).is_ok(),
                    "expected allowed on {engine:?}: {sql}"
                );
            }
        }
        // One engine's function is not the other's.
        for (sql, on) in [
            ("select date_trunc('month', created_at) from plants", pg),
            ("select \"lower\"(latin_name) from plants", pg),
            ("select to_tsvector('simple', latin_name) from plants", pg),
            ("select st_x(st_point(1, 2)) from plants", pg),
            ("select strftime('%Y', created_at) from plants", lite),
            ("select ifnull(latin_name, '') from plants", lite),
        ] {
            assert!(check(on, sql).is_ok(), "expected allowed on {on:?}: {sql}");
        }
        for (sql, on) in [
            ("select date_trunc('month', created_at) from plants", lite),
            ("select strftime('%Y', created_at) from plants", pg),
            // Quoted names keep their case on Postgres.
            ("select \"LOWER\"(latin_name) from plants", pg),
        ] {
            assert!(check(on, sql).is_err(), "expected refused on {on:?}: {sql}");
        }
        // Names that no deny-list had: state, files, memory, row sources, extensions, unknown.
        for call in [
            "repeat('x', 1000000000)",
            "string_agg(latin_name, '')",
            "array_agg(id)",
            "jsonb_agg(id)",
            "group_concat(latin_name)",
            "lpad('x', 1000000000)",
            "format('%1000000000s', 'x')",
            "printf('%1000000000d', 1)",
            "zeroblob(1000000000)",
            "randomblob(16)",
            "load_extension('x')",
            "readfile('/etc/passwd')",
            "last_insert_rowid()",
            "total_changes()",
            "changes()",
            "fts3_tokenizer('simple')",
            "generate_series(1, 1000000000)",
            "unnest(string_to_array('a,b', ','))",
            "nextval('s')",
            "currval('s')",
            "set_config('a', 'b', true)",
            "setseed(0.5)",
            "lo_import('/etc/passwd')",
            "dblink('x', 'y')",
            "query_to_json('select 1')",
            "st_estimatedextent('people', 'geom')",
            "postgis_full_version()",
            "a_function_of_the_tenant(id)",
        ] {
            for sql in [
                format!("select {call} from plants"),
                format!("select id from plants where {call} is not null"),
                format!("select id from plants order by {call}"),
                format!("select coalesce({call}, null) from plants"),
                format!("select id from plants where id in (select {call} from species)"),
                format!("select {call} over () from plants"),
            ] {
                for engine in [pg, lite] {
                    let r = check(engine, &sql);
                    assert!(r.is_err(), "expected refused on {engine:?}: {sql}");
                }
            }
        }
    }

    /// T-249: scoped AST hidden-column checks work identically on SQLite (which has no engine
    /// lens) and Postgres, closing subqueries, window functions, FILTER, column alias lists,
    /// whole-row references, DISTINCT ON, USING and shadowing aliases.
    #[test]
    fn ast_blocks_hidden_column_oracles_with_real_scopes_on_postgres_and_sqlite() {
        let m = test_map();
        let allowed = allowed_public();
        let pub_map = m.only(&allowed, EngineKind::Postgres);

        let must_allow = [
            "select * from people",
            "select id, score, email, token from people where score > 5 order by id",
            "select id, score as s from people order by s",
            "select id, score from people order by 1 desc, 2 asc",
            "select count(*) from people where score >= 0",
            "select p.id, o.label from people p join orders o on p.id = o.id",
            "select id from (select id from people where score > 1) sub order by sub.id",
            "select id, trim(both ' ' from label) from orders where id in (select id from orders)",
            "select id, extract(year from created_at) from plants",
            "select id, count(*) over (partition by score order by id) from people",
            "select id, count(*) filter (where score > 1) from people group by id",
            "select id from plants union select id from species",
            "select id from orders where label like 'a!%' escape '!'",
            "select id, count(*) over (order by id rows between 2 preceding and current row) from people",
            "select id, count(*) over (order by id rows between unbounded preceding and 1 following) from people",
        ];
        let must_refuse = [
            "select id from people where email = 'a@b.c'",
            "select id from people where email is not null",
            "select id from people where token is null",
            "select distinct email from people",
            "select distinct * from people",
            "select distinct on (email) id from people",
            "select count(email) from people",
            "select count(distinct email) from people",
            "select id, lower(email) from people",
            "select id, (email) from people",
            "select id, email || '' from people",
            "select case when email = 'a' then 1 else 0 end from people",
            "select id from people order by email",
            "select id, email as e from people order by e",
            "select id, email from people order by 2",
            "select *, id from people order by 1",
            "select id, email from people group by id",
            "select id from people group by email",
            "select count(*) as email from people group by email",
            "select id as email from people where email = 'a'",
            "select id, count(*) over (partition by email) from people",
            "select id, count(*) over (order by email) from people",
            "select count(*) filter (where email = 'a') from people",
            "select id from (select * from people) sub",
            "select id from (select id, email from people) sub",
            "select id from (select id from people where email = 'a') sub",
            "select id from people where exists (select 1 from people p2 where p2.email = 'a')",
            "select id from people p join people p2 using (email)",
            "select id from people as p(a, b, c, d) where p.a = 1",
            "select to_json(p) from people p",
            "select people from people",
            "select id from people union select email from people",
            "select people.id from orders as people",
            // Unresolved column name fails closed.
            "select id from people where nonexistent_col = 1",
            // Review of PUBQ-2, finding 4 (pins the hot spots of the walker):
            // a correlated name through a derived wildcard binds to the outer hidden column in
            // Postgres; only the by-name defence catches it.
            "select id from people where exists (select 1 from (select * from orders) o where email = 'a')",
            // Postgres attribute notation and whole-row arguments.
            "select id from people p where email(p) = 'a'",
            "select id from people p where (p).email = 'a'",
            // Array subscripts and Unicode-escaped names on a hidden column.
            "select id from people where token[1] = 'a'",
            "select id from people where U&\"\\0065mail\" = 'a'",
            // An output alias that is also a hidden input column.
            "select id as email from people order by email",
            // The ESCAPE expression of LIKE (Kimi review of PUBQ-2, finding 1).
            "select id from people where 'a' like 'aa' escape substr(token, 1, 1)",
            "select id from people where score = 1 or 'a' like 'aa' escape email",
            "select 'a' like 'aa' escape substr(email, 1, 1) from people",
            // A window frame bound over a hidden column (Kimi re-check of PUBQ-2).
            "select id, count(*) over (order by id rows between length(email) preceding and current row) from people",
            "select id, count(*) over (order by id rows between current row and length(token) following) from people",
        ];

        for engine in [EngineKind::Postgres, EngineKind::Sqlite] {
            for sql in &must_allow {
                let res = check_public_hidden_columns(engine, sql, &allowed, &pub_map, &m);
                assert!(!res.uses_hidden, "expected allowed on {engine:?}: {sql}");
            }
            for sql in &must_refuse {
                let res = check_public_hidden_columns(engine, sql, &allowed, &pub_map, &m);
                assert!(res.uses_hidden, "expected refused on {engine:?}: {sql}");
            }
        }

        // Postgres only: array subscripts in the select list and the keyword function `user`
        // (on SQLite `token[1]` is `token` with the alias `1`, and `user` is a column name).
        for sql in [
            "select token[1] from people",
            "select email[1] from people",
            "select id from people where 'a' ilike 'aa' escape substr(token, 1, 1)",
            "select id from people where 'a' similar to 'aa' escape substr(token, 1, 1)",
            "select user from people",
            "select system_user from people",
        ] {
            let res =
                check_public_hidden_columns(EngineKind::Postgres, sql, &allowed, &pub_map, &m);
            assert!(res.uses_hidden, "expected refused on Postgres: {sql}");
        }

        // Verify referenced_tables tracks ONLY tables actually referenced by the query.
        let res = check_public_hidden_columns(
            EngineKind::Sqlite,
            "select p.id, s.name from PLANTS p join species s on p.species_id = s.id",
            &allowed,
            &pub_map,
            &m,
        );
        assert!(!res.uses_hidden);
        assert_eq!(
            res.referenced_tables,
            ["plants", "species"]
                .into_iter()
                .map(str::to_string)
                .collect()
        );
    }
}
