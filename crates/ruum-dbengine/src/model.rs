//! The data types of the engine border.

use crate::error::EngineError;
use crate::role::RoleKind;
use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

/// The engine kinds (decision 14; `databases.engine`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    Postgres,
    Sqlite,
}

/// One database of the engine: the platform's IDs and where the data lives (`databases.cluster`
/// and `databases.engine_name`). The engine checks that the IDs match the location, so a
/// reference with another tenant's IDs finds nothing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DatabaseRef {
    pub tenant_id: Uuid,
    pub node_id: Uuid,
    /// The cluster ID (Postgres) or storage ID (SQLite).
    pub cluster: String,
    /// The neutral name in the cluster (`d_` + 16 hex) or the file path below
    /// `RUUM_SQLITE_DIR`. Never derived from a node or tenant ID.
    pub engine_name: String,
}

/// A database to make: by `createDatabase`, a copy (branch, `copyNode`, template) or a restore
/// into a new node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDatabase {
    pub tenant_id: Uuid,
    pub node_id: Uuid,
    /// The major version of the engine (`databases.engine_version`).
    pub engine_version: String,
    /// The extensions of the manifest (Postgres only; created in the schema `extensions`).
    pub extensions: Vec<String>,
    /// The name that the caller took from [`crate::DatabaseEngine::new_database_ref`] and wrote
    /// down before this call, so that a caller that stops half way can find what the engine made
    /// (card DBCOPY). A name serves one call only. `None`: the engine takes a fresh one.
    pub engine_name: Option<String>,
}

/// An engine database that the caller does not know
/// ([`crate::DatabaseEngine::unknown_databases`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownDatabase {
    /// The database, with the tenant and the node that it holds. A copy that stopped before its
    /// hand-over still holds those of its source.
    pub database: DatabaseRef,
    /// [`crate::DatabaseEngine::mark_in_use`] marked it.
    pub in_use: bool,
}

/// One role the engine made for a database (a row of `database_roles`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineRole {
    pub kind: RoleKind,
    /// The app binding of step 3; `None` for every kind of step 2.
    pub binding: Option<Uuid>,
    /// The neutral role name (`r_` + 16 hex).
    pub role_name: String,
}

/// A database the engine made, with its roles (one per kind of [`RoleKind::ALL`]; never an app
/// role).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedDatabase {
    pub database: DatabaseRef,
    pub roles: Vec<EngineRole>,
    /// A masked copy only (decision 0004-17): the keys, `UNIQUE` constraints, exclusion
    /// constraints, unique indexes and foreign keys on masked columns that could not be built
    /// again after the masking (a pseudonym collision, or a definition that does not fit the
    /// masked type), as `table.name`. Names only, never a value. Empty for every other copy and
    /// for a new database.
    pub left_out: Vec<String>,
}

// ---------------------------------------------------------------------------------- app roles

/// The role of one app binding on one database (card D-5; decisions 0004-14 and 0004-32): kind
/// `app_read` or `app_write`, a neutral name (`r_` + 16 random hex; never derived from the
/// binding, the app or the tenant).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppRole {
    pub database: DatabaseRef,
    pub kind: RoleKind,
    pub binding: Uuid,
    pub role_name: String,
    /// The role may not log in (`NOLOGIN`): its database is in the trash
    /// (`suspend_app_role`).
    pub suspended: bool,
}

impl AppRole {
    /// The role reference of this role (`RoleRef::app`).
    pub fn role_ref(&self) -> Result<crate::RoleRef, EngineError> {
        crate::RoleRef::app(self.database.clone(), self.kind, self.binding)
    }
}

/// A short-lived password of an app role and where the app connects (`app_credentials`).
///
/// `Debug` and `Display` never show the password; only [`AppCredentials::expose_password`] and
/// [`AppCredentials::expose_url`] hand it out, for the one place that gives it to the app
/// (`RUUM_BINDING_<NAME>`, card B-1d). Nobody logs, journals or audits it.
#[derive(Clone, PartialEq, Eq)]
pub struct AppCredentials {
    /// The role name (`r_` + 16 hex).
    pub role_name: String,
    /// The database name (`d_` + 16 hex).
    pub database: String,
    /// The host of the data cluster as the engine reaches it (the pooler replaces it with card
    /// I-4).
    pub host: String,
    pub port: u16,
    /// When the password stops working (`VALID UNTIL`).
    pub valid_until: OffsetDateTime,
    password: String,
}

impl AppCredentials {
    pub fn new(
        role_name: String,
        database: String,
        host: String,
        port: u16,
        valid_until: OffsetDateTime,
        password: String,
    ) -> AppCredentials {
        AppCredentials {
            role_name,
            database,
            host,
            port,
            valid_until,
            password,
        }
    }

    /// The password. Only for the hand-over to the app; never log it.
    pub fn expose_password(&self) -> &str {
        &self.password
    }

    /// `postgres://role:password@host:port/database`: the connection URL of the app. Only for
    /// the hand-over to the app; never log it. The names are neutral and the password is hex,
    /// so no part needs escaping.
    pub fn expose_url(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!(
            "postgres://{}:{}@{}:{}/{}",
            self.role_name, self.password, host, self.port, self.database
        )
    }
}

impl std::fmt::Debug for AppCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppCredentials")
            .field("role_name", &self.role_name)
            .field("database", &self.database)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("valid_until", &self.valid_until)
            .field("password", &"<hidden>")
            .finish()
    }
}

impl std::fmt::Display for AppCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}@{}:{}/{} (valid until {})",
            self.role_name, self.host, self.port, self.database, self.valid_until
        )
    }
}

// ------------------------------------------------------------------------------------ catalog

/// The schema of a database as the engine sees it, without the Ruum objects (`ruum_*`
/// schemas on Postgres, `ruum_*` objects and TEMP lens views on SQLite).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Catalog {
    pub tables: Vec<CatalogTable>,
}

/// The code of a database that a change can start ([`crate::DatabaseEngine::code_sites`]): the
/// functions of the tenant, and the places that call one without a word of it in the statement.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodeSites {
    /// The names of the functions, procedures and aggregates that can read anything.
    pub functions: std::collections::BTreeSet<String>,
    /// The OIDs of the relations where a write can start such a function (a trigger, a default, a
    /// check, a policy, an index) or that have a rule.
    pub relations: std::collections::BTreeSet<u32>,
    /// Those of [`Self::relations`] where an index or a check calls one. Postgres can work out such an
    /// expression while it plans a query over the table, also a query of its own for a foreign key.
    pub planned: std::collections::BTreeSet<u32>,
    /// An operator, a cast, a type, the check of a domain, extended statistics or the key of a
    /// partitioned table calls one: any statement can start it.
    pub anywhere: bool,
    /// The database has an enabled event trigger: every schema change starts it.
    pub events: bool,
}

impl CodeSites {
    pub fn is_empty(&self) -> bool {
        self.functions.is_empty() && self.relations.is_empty() && !self.anywhere && !self.events
    }
}

impl Catalog {
    /// The table `schema.name`, if the catalog has it.
    pub fn table(&self, schema: &str, name: &str) -> Option<&CatalogTable> {
        self.tables
            .iter()
            .find(|t| t.schema == schema && t.name == name)
    }
}

/// The kind of a relation (`DatabaseTable.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationKind {
    Table,
    View,
    MaterializedView,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogTable {
    /// The OID of the relation: a table that was dropped and made again has another one, also
    /// when it has no column (`ColumnIdentity::rel_oid` is the same number). `None` on SQLite.
    pub oid: Option<u32>,
    /// `public`, ... on Postgres; `main` on SQLite.
    pub schema: String,
    pub name: String,
    pub kind: RelationKind,
    pub columns: Vec<CatalogColumn>,
    /// The primary key columns, in key order.
    pub primary_key: Vec<String>,
    pub foreign_keys: Vec<ForeignKey>,
    /// The `rel_oid`s of the tables this table inherits from directly (`INHERITS`) or is a
    /// partition of, in OID order. A read of a parent returns the rows of its children too, so
    /// the classes follow this link ([`LensSpec::with_inheritance`]). Empty on SQLite.
    pub parents: Vec<u32>,
}

impl CatalogTable {
    pub fn column(&self, name: &str) -> Option<&CatalogColumn> {
        self.columns.iter().find(|c| c.name == name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogColumn {
    pub name: String,
    /// The SQL type name (Postgres `format_type`; SQLite the declared type, lowercase).
    pub data_type: String,
    pub nullable: bool,
    /// The column identity on Postgres (decision 0004: classes follow identity). `None` on
    /// SQLite, which has no stable column identity.
    pub identity: Option<ColumnIdentity>,
}

/// `rel_oid`, `attnum`, `type_oid` and `definition_hash` of `database_columns`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ColumnIdentity {
    pub rel_oid: u32,
    pub attnum: i16,
    pub type_oid: u32,
    /// What the column computes, for a column that computes something: a column of a view or a
    /// materialized view (its `_RETURN` rule, the rules of the views it reads and the functions
    /// it calls) and a generated column (its expression and the functions it calls). A hash;
    /// `None` for a plain table column. `CREATE OR REPLACE VIEW`, `ALTER COLUMN ... SET
    /// EXPRESSION` and `CREATE OR REPLACE FUNCTION` keep `rel_oid` and `attnum`, so a changed
    /// definition clears the confirmation like a retype (review-Q-2-1 F-1).
    pub definition: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKey {
    pub columns: Vec<String>,
    pub references_schema: String,
    pub references_table: String,
    pub references_columns: Vec<String>,
    /// What happens to the rows here on a delete and on an update there, as the engine stores it
    /// (Postgres `confdeltype` and `confupdtype`; SQLite `on_delete/on_update`). For comparing.
    pub actions: String,
}

/// What a view of the database computes ([`crate::DatabaseEngine::view_definitions`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewDefinition {
    pub name: String,
    /// The columns of the view, in order.
    pub columns: Vec<String>,
    /// The definition as the engine keeps it: the query (Postgres, every `*` written out), or the
    /// whole `CREATE VIEW` statement (SQLite).
    pub sql: String,
}

impl ViewDefinition {
    /// A view whose definition was not read. It says nothing about its columns, so the caller must
    /// take every one of them for restricted.
    pub fn unread(name: String) -> Self {
        Self {
            name,
            columns: Vec::new(),
            sql: String::new(),
        }
    }

    /// The bytes that count against [`ViewLimits::bytes`].
    pub fn bytes(&self) -> usize {
        let columns: usize = self.columns.iter().map(String::len).sum();
        self.name.len() + self.sql.len() + columns
    }
}

/// The most that one [`crate::DatabaseEngine::view_definitions`] gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewLimits {
    pub views: usize,
    /// The text of the definitions with the names of the views and their columns.
    pub bytes: usize,
}

/// A column of a table (`ColumnRef` of the contract).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ColumnRef {
    pub schema: String,
    pub table: String,
    pub column: String,
}

// ------------------------------------------------------------------------- classes and lens

/// The privacy class of a column (design 8.5; `DataClass` of the contract).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataClass {
    Normal,
    Personal,
    Secret,
}

impl DataClass {
    /// The stricter of two classes (`normal` < `personal` < `secret`).
    pub fn stricter(self, other: DataClass) -> DataClass {
        match (self, other) {
            (DataClass::Secret, _) | (_, DataClass::Secret) => DataClass::Secret,
            (DataClass::Personal, _) | (_, DataClass::Personal) => DataClass::Personal,
            _ => DataClass::Normal,
        }
    }
}

/// Makes `classes[to]` at least as strict as `classes[from]` for every `to` in `edges[from]`,
/// also over several steps. `edges` has one entry per class. A class goes up at most twice, so
/// the work is linear in the edges, whatever the depth of the links.
pub fn raise_classes(classes: &mut [DataClass], edges: &[Vec<usize>]) {
    let mut work: Vec<usize> = (0..classes.len())
        .filter(|i| classes[*i] != DataClass::Normal)
        .collect();
    while let Some(from) = work.pop() {
        let class = classes[from];
        for &to in &edges[from] {
            let raised = classes[to].stricter(class);
            if raised != classes[to] {
                classes[to] = raised;
                work.push(to);
            }
        }
    }
}

/// What the lens views of a database must mask: the effective class of each column
/// (`coalesce(confirmed_class, 'personal')`). The catalog sync of the platform computes it
/// from `database_columns`; a column missing here counts as `personal` (fails safe).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LensSpec {
    pub columns: Vec<(ColumnRef, DataClass)>,
}

impl LensSpec {
    /// The effective class of a column: `personal` when the spec does not name it.
    pub fn class_of(&self, column: &ColumnRef) -> DataClass {
        self.columns
            .iter()
            .find(|(c, _)| c == column)
            .map(|(_, class)| *class)
            .unwrap_or(DataClass::Personal)
    }

    /// The classes with inheritance (deep review 1, SQL-3): a read of a parent table returns the
    /// rows of its inheritance children and partitions, so a column of a parent has the strictest
    /// class of its own and of the column of the same name in every descendant. A descendant's
    /// column that this spec does not name counts as `personal`. The same spec when no table of
    /// `catalog` has a parent.
    pub fn with_inheritance(&self, catalog: &Catalog) -> LensSpec {
        if catalog.tables.iter().all(|t| t.parents.is_empty()) {
            return self.clone();
        }
        let known: HashMap<&ColumnRef, DataClass> =
            self.columns.iter().map(|(c, k)| (c, *k)).collect();
        let mut names: Vec<ColumnRef> = Vec::new();
        let mut places: HashMap<(u32, &str), usize> = HashMap::new();
        let mut links: Vec<(usize, &[u32], &str)> = Vec::new();
        for t in &catalog.tables {
            for c in &t.columns {
                let at = names.len();
                names.push(ColumnRef {
                    schema: t.schema.clone(),
                    table: t.name.clone(),
                    column: c.name.clone(),
                });
                if let Some(i) = c.identity {
                    places.insert((i.rel_oid, c.name.as_str()), at);
                }
                links.push((at, t.parents.as_slice(), c.name.as_str()));
            }
        }
        let mut classes: Vec<DataClass> = names
            .iter()
            .map(|c| known.get(c).copied().unwrap_or(DataClass::Personal))
            .collect();
        let mut edges: Vec<Vec<usize>> = vec![Vec::new(); names.len()];
        for (child, parents, name) in links {
            for p in parents {
                if let Some(parent) = places.get(&(*p, name)) {
                    edges[child].push(*parent);
                }
            }
        }
        raise_classes(&mut classes, &edges);
        LensSpec {
            columns: names.into_iter().zip(classes).collect(),
        }
    }
}

/// The platform side of a catalog sync (cards D-2, K-1, Q-2, Q-3). The engine reads its
/// catalog, hands it to [`CatalogSync::sync`], and rebuilds the lens views from the answer in
/// the same engine transaction (decision 0004-34 f).
#[async_trait]
pub trait CatalogSync: Send + Sync {
    /// The engine committed the `up` of [`crate::DatabaseEngine::apply_migration`]; it calls this
    /// before the sync that follows, and never for a dry run or an `up` that was rolled back. An
    /// engine without column identity must call it: the sync then follows the names through the text
    /// of `up`.
    fn up_committed(&self) {}

    /// Records the catalog (new, renamed, retyped and dropped columns) and returns the classes
    /// the lens views must use.
    async fn sync(&self, catalog: &Catalog) -> Result<LensSpec, EngineError>;
}

// ----------------------------------------------------------------------------- statements

/// A value of a parameter or a result cell. Postgres maps its types onto these; SQLite has
/// the first five storage classes only (`Null`, `Int`, `Float`, `Text`, `Bytes`).
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    /// A number that does not fit an `i64` or `f64` exactly (`numeric`), as decimal text.
    Numeric(String),
    Text(String),
    Bytes(Vec<u8>),
    Json(serde_json::Value),
    Timestamp(OffsetDateTime),
    Date(time::Date),
    Uuid(Uuid),
    Array(Vec<Value>),
}

impl Value {
    /// The size of the value for the size cap of a result (`StatementRequest::max_bytes`): the
    /// bytes of a text, a byte string or a JSON text, 8 for a number or a time, 16 for a UUID,
    /// the sum of the elements for an array.
    pub fn size_bytes(&self) -> u64 {
        match self {
            Value::Null => 0,
            Value::Bool(_) => 1,
            Value::Int(_) | Value::Float(_) | Value::Timestamp(_) => 8,
            Value::Date(_) => 4,
            Value::Uuid(_) => 16,
            Value::Numeric(s) | Value::Text(s) => s.len() as u64,
            Value::Bytes(b) => b.len() as u64,
            Value::Json(j) => j.to_string().len() as u64,
            Value::Array(items) => items.iter().map(Value::size_bytes).sum(),
        }
    }
}

/// `read` runs in a read-only transaction; `write` may change data (`QueryMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatementMode {
    Read,
    Write,
}

/// One untrusted statement of the query API. The engine runs it in its own transaction, with
/// the timeout and the row cap, in a session of the role of the request.
#[derive(Debug, Clone, PartialEq)]
pub struct StatementRequest {
    /// Exactly one statement.
    pub sql: String,
    pub params: Vec<Value>,
    pub mode: StatementMode,
    pub timeout: Duration,
    /// The most rows the result holds; the engine reports `truncated` when there were more.
    pub max_rows: u64,
    /// The most bytes of row values the result holds ([`Value::size_bytes`] of each cell; design
    /// 8.5 "row and size caps"). The engine stops reading rows at the first row that would go
    /// over it and reports `truncated`, or at the first row whose decoded cells would take too
    /// much memory (many `NULL`s in arrays, very long numbers). `None`: only `max_rows` caps the
    /// result (and a high bound on the memory).
    pub max_bytes: Option<u64>,
}

/// A column of a result (engine side of `ResultColumn`; the query layer adds the class and the
/// masking).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultColumn {
    pub name: String,
    /// The SQL type name of the value as the caller gets it.
    pub type_name: String,
    /// The table column this result column comes from, when it is a plain column.
    pub source: Option<ColumnRef>,
}

/// The result of one statement.
#[derive(Debug, Clone, PartialEq)]
pub struct StatementOutcome {
    pub columns: Vec<ResultColumn>,
    pub rows: Vec<Vec<Value>>,
    /// More rows than `max_rows` existed, or the rows went over `max_bytes`; `rows` holds the
    /// rows before the cut.
    pub truncated: bool,
    /// The rows a write changed; `None` for a read.
    pub rows_affected: Option<u64>,
}

/// Whether the request's transaction is still open after an untrusted statement (decision
/// 0004-34 d). Every engine checks it after each untrusted statement, in a query and in each
/// statement of a migration's `up`; [`TransactionState::require_open`] turns `Ended` into the
/// error that fails the request (the engine then closes the connection).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionState {
    Open,
    Ended,
}

impl TransactionState {
    pub fn require_open(self) -> Result<(), EngineError> {
        match self {
            TransactionState::Open => Ok(()),
            TransactionState::Ended => Err(EngineError::TransactionEnded),
        }
    }
}

// ----------------------------------------------------------------------------- migrations

/// A migration's `up` (decision 19). It runs as `owner` in one transaction; a failure rolls
/// back everything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationRequest {
    /// One or more statements.
    pub up: String,
    pub timeout: Duration,
    /// Run `up`, read the catalog it leaves, then roll back (decision 0004-26 says who may).
    pub dry_run: bool,
}

/// The result of a migration that ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationOutcome {
    /// The catalog as `up` left it, read inside its transaction (for a dry run: what it would
    /// have made).
    pub catalog: Catalog,
    /// What the end of the migration took from `PUBLIC` in the user's schema, as `table t` or
    /// `routine f(integer)` (backlog D2-7): the rights on relations, and `EXECUTE` on the routines that
    /// run with the rights of their owner. The apps of the database keep that `EXECUTE` by name.
    /// Empty for a dry run and on an engine without rights.
    pub closed_to_public: Vec<String>,
}

// ------------------------------------------------------------------------ copies and backups

/// What data a copy takes (`DataCopy` of the contract) and, for `masked`, how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyData {
    /// Real data (only a person with `manage` on the source; the platform checks it).
    Full,
    /// The schema, no rows. The plan's `secret` columns ([`MaskAs::Null`]) lose their
    /// defaults (Kimi review of D-3b on `main`, finding 1): a secret default is a real value.
    /// The columns of views lose theirs whatever their class, here and in `Masked`.
    /// Its `personal` columns are not used; `planned_from` is checked as for `Masked`.
    SchemaOnly(MaskPlan),
    /// `personal` columns as pseudonyms under the SOURCE key (retyped to `text`), `secret`
    /// columns as `NULL` (decision 0004-25; cards D-3, Q-2, Q-3).
    Masked(MaskPlan),
}

/// The columns a masked copy changes. A column of the source that the plan does not name is
/// copied as it is, so the platform names every `personal` and `secret` column.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MaskPlan {
    pub columns: Vec<(ColumnRef, MaskAs)>,
    /// Every column of the tables of the database's own schema in the catalog that the plan was
    /// made from, also the `normal` ones, with its identity. The platform reads that catalog
    /// before the engine drains the source, so a migration can add, drop, rename or swap
    /// columns or tables in between. When this is set, the engine refuses the copy with
    /// [`crate::EngineError::NotReady`] (try again) unless the columns of its own schema are
    /// exactly these, with the same identity (review FU-1-3 of Kimi, and FU1-R10-2 of the
    /// Kimi review of run 10). `None` skips the check (unit tests that build a plan by hand).
    pub planned_from: Option<Vec<PlannedColumn>>,
}

/// A column of the catalog that a mask plan was made from ([`MaskPlan::planned_from`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedColumn {
    pub column: ColumnRef,
    /// The column's identity in that catalog (Postgres). A `TEMPLATE` copy keeps `rel_oid`,
    /// `attnum` and `type_oid`, so a rename, a swap or a drop and add of a column or a table
    /// after the plan shows as a change. `None` when the engine has no column identity.
    pub identity: Option<ColumnIdentity>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MaskAs {
    /// The pseudonym of the value under the source's key, as `text`.
    Pseudonym,
    /// `NULL` for a non-empty value; an empty value (`NULL` or the empty string) is kept as it
    /// is (`DataCopy` of the contract, design 8.5). The `NOT NULL` constraint is dropped.
    Null,
}

/// A restore point (`database_restore_points`): a time and, on Postgres, the WAL position.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RestorePointMark {
    pub at: OffsetDateTime,
    /// `pg_create_restore_point` / the LSN (Postgres only).
    pub wal_lsn: Option<String>,
}

// ------------------------------------------------------------------------------------ export

/// The export formats of `exportTypedNode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    /// Postgres: `pg_dump` plain format; SQLite: `.dump`.
    Sql,
    /// The engine's native file (SQLite only).
    Sqlite,
}

/// An export: the content only, never a key, a Ruum schema, a role or a grant (decision
/// 0004-29).
pub struct Export {
    pub format: ExportFormat,
    pub content_type: &'static str,
    pub body: BoxStream<'static, Result<Bytes, EngineError>>,
}

impl std::fmt::Debug for Export {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Export")
            .field("format", &self.format)
            .field("content_type", &self.content_type)
            .finish_non_exhaustive()
    }
}

impl Export {
    /// Reads the whole body (tests and small exports).
    pub async fn into_bytes(self) -> Result<Vec<u8>, EngineError> {
        use futures::StreamExt;
        let mut out = Vec::new();
        let mut body = self.body;
        while let Some(chunk) = body.next().await {
            out.extend_from_slice(&chunk?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(name: &str, rel: u32, parents: &[u32], columns: &[&str]) -> CatalogTable {
        CatalogTable {
            oid: Some(rel),
            schema: "public".into(),
            name: name.into(),
            kind: RelationKind::Table,
            columns: columns
                .iter()
                .enumerate()
                .map(|(i, n)| CatalogColumn {
                    name: n.to_string(),
                    data_type: "text".into(),
                    nullable: true,
                    identity: Some(ColumnIdentity {
                        rel_oid: rel,
                        attnum: i as i16 + 1,
                        type_oid: 25,
                        definition: None,
                    }),
                })
                .collect(),
            primary_key: vec![],
            foreign_keys: vec![],
            parents: parents.to_vec(),
        }
    }

    fn column(table: &str, column: &str) -> ColumnRef {
        ColumnRef {
            schema: "public".into(),
            table: table.into(),
            column: column.into(),
        }
    }

    /// Deep review 1, SQL-3: the class goes up over every level and every parent, a column that
    /// the spec does not name counts as `personal`, and nothing goes down to a sibling.
    #[test]
    fn a_parent_gets_the_strictest_class_of_its_descendants() {
        let catalog = Catalog {
            tables: vec![
                table("a", 1, &[], &["x", "y"]),
                table("b", 2, &[], &["x"]),
                table("mid", 3, &[1, 2], &["y", "x"]),
                table("leaf", 4, &[3], &["x", "y"]),
                table("other", 5, &[1], &["x", "y"]),
            ],
        };
        let normal = |t: &str, c: &str| (column(t, c), DataClass::Normal);
        let spec = LensSpec {
            columns: vec![
                normal("a", "x"),
                normal("a", "y"),
                normal("b", "x"),
                normal("mid", "x"),
                normal("mid", "y"),
                (column("leaf", "x"), DataClass::Secret),
                normal("other", "x"),
                normal("other", "y"),
            ],
        };
        let out = spec.with_inheritance(&catalog);
        for t in ["a", "b", "mid", "leaf"] {
            assert_eq!(out.class_of(&column(t, "x")), DataClass::Secret, "{t}");
        }
        for t in ["a", "mid", "leaf"] {
            assert_eq!(out.class_of(&column(t, "y")), DataClass::Personal, "{t}");
        }
        for c in ["x", "y"] {
            assert_eq!(out.class_of(&column("other", c)), DataClass::Normal);
        }
        let flat = Catalog {
            tables: vec![table("a", 1, &[], &["x"])],
        };
        assert_eq!(spec.with_inheritance(&flat), spec);
    }
}
