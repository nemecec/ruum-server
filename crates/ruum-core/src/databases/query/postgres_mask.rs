//! The privacy filter of the query API (card Q-2; design 8.5; decisions 0004-3, 0004-4, 0004-5,
//! 0004-37 and 0005 B-2): the class of each result column, the markers of an agent's result, the
//! columns that a write reads or writes (`403 class_read_required`), and the destructive
//! statements of an agent.
//!
//! **The engine holds the line; this module labels.** On an engine with a lens
//! (`DatabaseEngine::has_lens`, the Postgres engine), the statement of an agent without
//! `read_personal` runs in a `masked_read` or `masked_write` session that sees only the views of
//! `ruum_masked`, so every clause reads pseudonyms, and `secret` columns and `personal` columns
//! of a tenant-defined type (0005 B-2) read as the lens constant
//! ([`SECRET_CONSTANT`](ruum_dbengine::postgres::lens::SECRET_CONSTANT)). An agent with
//! `read_personal` and a person without `manage` read through `ruum_nosecret`. What this module
//! computes from the text of a statement (the columns it reads) only chooses the class and the
//! marker of a result column, and refuses agent writes early. A mistake here can hide too much or
//! label a column wrongly, but it cannot show a value that the lens hides.
//!
//! # The class of a result column
//!
//! `ResultColumn.data_class` is the strictest class of the columns that the result column reads
//! (`normal` < `personal` < `secret`):
//!
//! - a plain column (the engine names its source column) has the class of that column;
//! - an expression of the top-level `SELECT` has the strictest class of the columns it names; a
//!   name that the server cannot resolve counts as `personal`; an expression that names no
//!   column (a constant, a parameter, `count(*)`, `current_user`) is `normal` and never masked;
//! - when the server cannot tell which item of the select list a result column is (a set
//!   operation, two wildcards), the class is the strictest class of every column the statement
//!   names, and at least `personal`.
//!
//! `EXPLAIN` gives the plan as text: its column is `normal`. A plan holds the constants of the
//! statement and also those of the views, policies and defaults that it uses, which are text of
//! the schema and can be real values. So only a person with `manage` runs it
//! ([`super::rules::catalog_text_refusal`]; deep review 1, SQL-4).
//!
//! The classes of the columns come from the column store (card K-1) and the head manifest's
//! `data_classes`, the stricter of the two ([`ClassMap`]): a column that is in neither counts as
//! `personal`.
//!
//! # Markers ([`mark_result`])
//!
//! For a caller that reads through the `masked` lens:
//!
//! - `secret` column: every value that is not `NULL` becomes `{"$ruum": "hidden", "class":
//!   "secret"}` (`masking: hidden`);
//! - `personal` column: a value that is a pseudonym (`p_` and 12 hex characters) becomes
//!   `{"$ruum": "pseudonym", "id": ...}`; the lens constant (a `personal` column of a
//!   tenant-defined type, decision 0004-37 a) becomes `{"$ruum": "hidden", "class":
//!   "personal"}`; another value of an expression over pseudonyms (for example
//!   `length(email)`) stays as the engine computed it. Another value of a plain column (the
//!   engine names its source) can only come from a lens that is behind the classes: it becomes
//!   the hidden marker, and the server logs a warning (fail closed, review-Q-2-1 F-6). `masking`
//!   is `hidden` when every value that is not `NULL` is the constant (or hidden so), else
//!   `pseudonym`.
//!
//! For a caller that reads through the `nosecret` lens (an agent with `read_personal`, a person
//! without `manage`): every value of a `secret` column that is not `NULL` becomes the `secret`
//! marker. `personal` values are shown.
//!
//! For both lenses, a value that is exactly the lens constant in a column of a table or view
//! (the engine names a source) becomes the hidden marker even when the column's class is
//! `normal`: the lens masks the `personal` columns of a tenant view over a `secret` column like
//! `secret` (`lens.rs`, review-Q-1 N-9), and the platform does not know that class.
//!
//! # Writes ([`Footprint::write_class`])
//!
//! A write statement (`INSERT`, `UPDATE`, `DELETE`, `MERGE`, also in a `WITH`) reads or writes
//! every column it names anywhere: the target columns, `SET`, `WHERE`, subqueries, `RETURNING`,
//! the `SELECT` of an `INSERT`. An `INSERT` without a column list writes every column of its
//! table. A name that the server cannot resolve counts as `personal` (fail closed).
//!
//! # Destructive statements ([`Footprint::destructive`])
//!
//! `TRUNCATE`, a `DELETE` or `UPDATE` without `WHERE` (also inside a `WITH`), and schema changes
//! (a `WHERE` that holds for every row by its form, like `WHERE true`, counts as none)
//! of an agent never run at once (contract: `202` with an approval, card A-2).

use super::own_schema;
use ruum_dbengine::{DataClass, EngineKind, ViewDefinition, ViewLimits};
use sqlparser::dialect::{Dialect, PostgreSqlDialect, SQLiteDialect};
use sqlparser::tokenizer::{Token, Tokenizer};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// The lens constant of a masked value (`ruum_dbengine::postgres::lens::SECRET_CONSTANT`).
pub use ruum_dbengine::postgres::lens::SECRET_CONSTANT;

/// The stricter of two classes (`normal` < `personal` < `secret`).
pub fn stricter(a: DataClass, b: DataClass) -> DataClass {
    fn rank(c: DataClass) -> u8 {
        match c {
            DataClass::Normal => 0,
            DataClass::Personal => 1,
            DataClass::Secret => 2,
        }
    }
    if rank(b) > rank(a) { b } else { a }
}

// ------------------------------------------------------------------------------- classes

/// The classes of the columns of the database's own schema (`public`, SQLite `main`), by table.
/// Names are as the engine has them (case-sensitive).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClassMap {
    tables: HashMap<String, HashMap<String, DataClass>>,
    /// Every column name, in ASCII lower case and as is: [`ClassMap::has_column`] answers
    /// without a scan of every column (Kimi re-check 4 of V-1b: a statement of many reserved
    /// words made millions of comparisons before the statement timeout).
    /// The strictest class per name, so the index also answers [`ClassMap::strictest_named`].
    folded_names: HashMap<String, DataClass>,
    exact_names: HashMap<String, DataClass>,
}

impl ClassMap {
    /// Adds a column with `class`, or makes its class stricter.
    pub fn add(&mut self, table: &str, column: &str, class: DataClass) {
        let cols = self.tables.entry(table.to_string()).or_default();
        let c = cols.entry(column.to_string()).or_insert(class);
        *c = stricter(*c, class);
        let f = self
            .folded_names
            .entry(column.to_ascii_lowercase())
            .or_insert(class);
        *f = stricter(*f, class);
        let e = self.exact_names.entry(column.to_string()).or_insert(class);
        *e = stricter(*e, class);
    }

    /// Whether a column of any table has `name` ([`Name::matches`]).
    fn has_column(&self, name: &Name) -> bool {
        self.strictest_named(name).is_some()
    }

    /// The strictest class of the columns of every table that `name` can mean
    /// ([`Name::matches`]: an unquoted name compares without ASCII case, so `email` covers a
    /// quoted `"EMAIL"` too); `None` when no column has the name.
    fn strictest_named(&self, name: &Name) -> Option<DataClass> {
        if name.fold || !name.quoted {
            self.folded_names
                .get(&name.text.to_ascii_lowercase())
                .copied()
        } else {
            self.exact_names.get(&name.text).copied()
        }
    }

    /// Whether a column is `secret`: of any table, or of the tables that `words` can name (in
    /// lower case, [`super::rules::statement_words`]).
    pub fn has_secret(&self, words: Option<&BTreeSet<String>>) -> bool {
        self.tables.iter().any(|(t, cols)| {
            words.is_none_or(|w| w.contains(&t.to_lowercase()))
                && cols.values().any(|c| *c == DataClass::Secret)
        })
    }

    /// The class of a column, if the map has it.
    pub fn class(&self, table: &str, column: &str) -> Option<DataClass> {
        self.tables.get(table).and_then(|t| t.get(column)).copied()
    }

    /// Names of all tables stored in the map (for scoped AST resolution, card PUBQ-2).
    pub(super) fn table_names(&self) -> impl Iterator<Item = &str> {
        self.tables.keys().map(String::as_str)
    }

    /// Resolves a table name under `engine` identifier folding rules, returning the canonical
    /// table key in the map.
    pub(super) fn resolve_table(
        &self,
        engine: EngineKind,
        name: &str,
        quoted: bool,
    ) -> Option<&str> {
        match engine {
            EngineKind::Sqlite => self
                .tables
                .keys()
                .find(|t| t.eq_ignore_ascii_case(name))
                .map(String::as_str),
            EngineKind::Postgres => {
                if quoted {
                    self.tables.get_key_value(name).map(|(k, _)| k.as_str())
                } else {
                    let lower = name.to_ascii_lowercase();
                    self.tables.get_key_value(&lower).map(|(k, _)| k.as_str())
                }
            }
        }
    }

    /// Resolves a column name inside `table` under `engine` identifier folding rules. On SQLite
    /// (case-insensitive), folds all matching case variants with `stricter`.
    pub(super) fn resolve_column(
        &self,
        engine: EngineKind,
        table: &str,
        column: &str,
        quoted: bool,
    ) -> Option<DataClass> {
        let cols = self.tables.get(table)?;
        match engine {
            EngineKind::Sqlite => cols
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case(column))
                .map(|(_, c)| *c)
                .reduce(stricter),
            EngineKind::Postgres => {
                if quoted {
                    cols.get(column).copied()
                } else {
                    let lower = column.to_ascii_lowercase();
                    cols.get(&lower).copied()
                }
            }
        }
    }

    /// The strictest class across all columns of `table` (`Personal` if unknown).
    pub(super) fn strictest_table_class(&self, table: &str) -> DataClass {
        self.whole_table(table)
    }

    /// The strictest class of any column matching `column` across all tables in the map under
    /// `engine` folding rules.
    pub(super) fn strictest_column_by_name(
        &self,
        engine: EngineKind,
        column: &str,
        quoted: bool,
    ) -> Option<DataClass> {
        if engine == EngineKind::Sqlite || !quoted {
            self.folded_names.get(&column.to_ascii_lowercase()).copied()
        } else {
            self.exact_names.get(column).copied()
        }
    }

    /// The table of `name` as written (an unquoted name folds to lower case on Postgres; SQLite
    /// compares names without case).
    fn table_name(&self, name: &Name) -> Option<String> {
        self.tables
            .keys()
            .find(|t| name.matches(t))
            .map(String::to_string)
    }

    fn column_names<'a>(&'a self, table: &str) -> impl Iterator<Item = (&'a String, DataClass)> {
        self.tables
            .get(table)
            .into_iter()
            .flat_map(|t| t.iter().map(|(k, v)| (k, *v)))
    }

    /// The strictest class of every column of a table (`personal` for a table the map does not
    /// have).
    fn whole_table(&self, table: &str) -> DataClass {
        match self.tables.get(table) {
            Some(cols) => cols.values().copied().fold(DataClass::Normal, stricter),
            None => DataClass::Personal,
        }
    }

    /// The map of `keep` only (names as the engine has them; SQLite compares without case):
    /// the tables of a public schema (card V-1b).
    pub fn only(&self, keep: &HashSet<String>, engine: EngineKind) -> ClassMap {
        let tables = self
            .tables
            .iter()
            .filter(|(t, _)| match engine {
                EngineKind::Postgres => keep.contains(t.as_str()),
                EngineKind::Sqlite => keep.iter().any(|k| k.eq_ignore_ascii_case(t)),
            })
            .map(|(t, c)| (t.clone(), c.clone()))
            .collect::<HashMap<_, _>>();
        let mut map = ClassMap::default();
        for (t, cols) in tables {
            for (c, k) in cols {
                map.add(&t, &c, k);
            }
        }
        map
    }

    /// Makes the classes of the `views` that a public query can reach through `tables` at least
    /// `personal` where a view column is computed from a restricted column (card PRIV-1, finding
    /// PV-10).
    ///
    /// The lens runs a view over masked relations, so such a column holds a pseudonym, or something
    /// computed from pseudonyms, also when a person confirmed the view column as `normal`: `select
    /// email as ref from people`. A visitor could then link records by it, in the answer, in a
    /// filter, a join or a group, or in an expression that changes its shape. With the stricter
    /// class the public lens hides it and the query check refuses every other use.
    ///
    /// Read from the text of the definition, fail closed: in a view that names a restricted column,
    /// a column whose item cannot be read is restricted, and every column is when the view has a
    /// subquery, a `WITH`, a set operation or a function with an alias in its `FROM`. A view that only filters by a restricted column keeps
    /// its plain columns. More views, or more text, than one check may read: every column of the
    /// views in `tables` is restricted. Only the public path uses this; a materialized view holds
    /// stored values, and the class that a person gave its columns stands.
    pub fn restrict_views(
        &mut self,
        engine: EngineKind,
        views: &[ViewDefinition],
        tables: &HashSet<String>,
    ) {
        let same = |a: &str, b: &str| match engine {
            EngineKind::Postgres => a == b,
            EngineKind::Sqlite => a.eq_ignore_ascii_case(b),
        };
        let key = |name: &str| match engine {
            EngineKind::Postgres => name.to_string(),
            EngineKind::Sqlite => name.to_ascii_lowercase(),
        };
        let by_name: HashMap<String, usize> = views
            .iter()
            .enumerate()
            .map(|(i, v)| (key(&v.name), i))
            .collect();
        let index = |name: &str| by_name.get(&key(name)).copied();
        // The views to read, inner ones first (a view cannot read itself in either engine).
        let mut order: Vec<usize> = Vec::new();
        let mut seen: HashSet<usize> = HashSet::new();
        let mut bytes = 0usize;
        let mut stack: Vec<(usize, bool)> = tables
            .iter()
            .filter_map(|t| index(t))
            .map(|i| (i, false))
            .collect();
        while let Some((i, done)) = stack.pop() {
            if done {
                order.push(i);
                continue;
            }
            if !seen.insert(i) {
                continue;
            }
            bytes = bytes.saturating_add(views[i].bytes());
            if seen.len() > VIEW_LIMITS.views || bytes > VIEW_LIMITS.bytes {
                for v in views
                    .iter()
                    .filter(|v| tables.iter().any(|t| same(t, &v.name)))
                {
                    self.restrict_columns(v, |_| DataClass::Personal);
                }
                return;
            }
            stack.push((i, true));
            for t in tokens(engine, &views[i].sql).unwrap_or_default() {
                // An unquoted name in Postgres is written in lower case already.
                if let T::Word(_, name) | T::Quoted(name) = &t
                    && let Some(inner) = index(name)
                {
                    stack.push((inner, false));
                }
            }
        }
        for i in order {
            let view = &views[i];
            let f = Footprint::of_view(engine, &view.sql, self);
            if !f.reads_restricted(self) {
                continue;
            }
            let classes = if f.derived {
                vec![DataClass::Personal; view.columns.len()]
            } else if f.star {
                // Each column has the name of the column it shows (SQLite keeps the `*`).
                let named = |c: &String| {
                    let name = Name {
                        text: c.clone(),
                        quoted: true,
                        fold: f.fold,
                    };
                    f.class_of(&Ref::Column(None, name), self)
                };
                view.columns.iter().map(named).collect()
            } else {
                f.column_classes(view.columns.len(), self)
            };
            self.restrict_columns(view, |c| classes[c]);
        }
    }

    fn restrict_columns(&mut self, view: &ViewDefinition, class: impl Fn(usize) -> DataClass) {
        if view.sql.is_empty() {
            // The engine did not read it ([`ViewDefinition::unread`]): every column that the
            // server knows of the view.
            let known: Vec<(String, String)> = self
                .tables
                .iter()
                .filter(|(t, _)| t.eq_ignore_ascii_case(&view.name))
                .flat_map(|(t, cols)| cols.keys().map(|c| (t.clone(), c.clone())))
                .collect();
            for (table, column) in known {
                self.add(&table, &column, DataClass::Personal);
            }
        }
        for (i, column) in view.columns.iter().enumerate() {
            // `normal` never loosens a class (`add` keeps the stricter one), but it would make a
            // column that the store does not have yet `normal`.
            if class(i) != DataClass::Normal {
                self.add(&view.name, column, class(i));
            }
        }
    }

    /// [`ClassMap::fingerprint`] of every table.
    pub fn fingerprint_all(&self) -> [u8; 32] {
        self.fingerprint(&self.tables.keys().cloned().collect())
    }

    /// A deterministic fingerprint of the column classes of every table in the map, and of
    /// `tables` also when the map does not have them (used in the public query cache key so any
    /// class tightening or newly discovered column invalidates cached results immediately; card
    /// V-1b). Every table counts, not only the listed ones: a listed view can read a table that is
    /// not listed, and its classes decide how the statement runs (card CORE-3).
    pub fn fingerprint(&self, tables: &BTreeSet<String>) -> [u8; 32] {
        let all: BTreeSet<&str> = tables
            .iter()
            .map(String::as_str)
            .chain(self.table_names())
            .collect();
        let mut h = blake3::Hasher::new();
        for table in all {
            h.update(&(table.len() as u64).to_le_bytes());
            h.update(table.as_bytes());
            if let Some(cols) = self.tables.get(table) {
                let sorted: BTreeMap<&str, DataClass> =
                    cols.iter().map(|(c, &k)| (c.as_str(), k)).collect();
                h.update(&(sorted.len() as u64).to_le_bytes());
                for (col, class) in sorted {
                    h.update(&(col.len() as u64).to_le_bytes());
                    h.update(col.as_bytes());
                    let tag = match class {
                        DataClass::Normal => 0u8,
                        DataClass::Personal => 1u8,
                        DataClass::Secret => 2u8,
                    };
                    h.update(&[tag]);
                }
            } else {
                h.update(&0u64.to_le_bytes());
            }
        }
        *h.finalize().as_bytes()
    }
}

/// Builds the [`ClassMap`] of the database's own schema: each live column of the column store
/// with its effective class, made stricter by the head manifest's `data_classes`.
pub fn class_map(
    engine: EngineKind,
    store: &[(String, String, String, DataClass)],
    manifest: &HashMap<String, DataClass>,
) -> ClassMap {
    let own = own_schema(engine);
    let mut map = ClassMap::default();
    for (schema, table, column, class) in store {
        if schema == own {
            let key = super::class_key(schema, table, column);
            let from_manifest = manifest.get(&key).copied().unwrap_or(DataClass::Personal);
            map.add(table, column, stricter(*class, from_manifest));
        }
    }
    // A manifest key of a column that the store does not have yet (a store that lags behind):
    // never less than `personal`.
    for (key, class) in manifest {
        if let Some((schema, table, column)) = parse_class_key(key)
            && schema == own
            && map.class(&table, &column).is_none()
        {
            map.add(&table, &column, stricter(*class, DataClass::Personal));
        }
    }
    map
}

/// Splits a `data_classes` key (`schema.table.column`; a part with a dot or a double quote is
/// quoted as in SQL) into its three parts.
pub fn parse_class_key(key: &str) -> Option<(String, String, String)> {
    let mut parts = Vec::new();
    let mut chars = key.chars().peekable();
    loop {
        let mut part = String::new();
        if chars.peek() == Some(&'"') {
            chars.next();
            loop {
                match chars.next()? {
                    '"' if chars.peek() == Some(&'"') => {
                        chars.next();
                        part.push('"');
                    }
                    '"' => break,
                    c => part.push(c),
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == '.' {
                    break;
                }
                part.push(c);
                chars.next();
            }
        }
        parts.push(part);
        match chars.next() {
            Some('.') => continue,
            None => break,
            Some(_) => return None,
        }
    }
    match <[String; 3]>::try_from(parts) {
        Ok([s, t, c]) if !s.is_empty() && !t.is_empty() && !c.is_empty() => Some((s, t, c)),
        _ => None,
    }
}

// --------------------------------------------------------------------------- the footprint

/// A name in a statement: unquoted names compare without case (Postgres folds them to lower
/// case; SQLite compares without case), quoted names exactly (SQLite: without case too).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Name {
    text: String,
    quoted: bool,
    fold: bool,
}

impl Name {
    /// Whether two names of one statement are the same: SQLite compares without case, Postgres
    /// folds an unquoted name to lower case and compares exactly, so `"P"` is neither `"p"` nor
    /// `P`, and `"p"` is `P` (Kimi's second review of PRIV-1, finding 3).
    fn same(&self, other: &Name) -> bool {
        let folded = |n: &Name| {
            if n.quoted {
                n.text.clone()
            } else {
                n.text.to_ascii_lowercase()
            }
        };
        if self.fold {
            self.text.eq_ignore_ascii_case(&other.text)
        } else {
            folded(self) == folded(other)
        }
    }

    /// SQLite compares names without case. Postgres folds an unquoted name to lower case
    /// (ASCII only in UTF-8) and compares exactly, so an unquoted `people` never means a quoted
    /// table `"PEOPLE"` (Kimi re-check 7 of V-1b: a case-insensitive match picked whichever of
    /// the two the map listed first).
    fn matches(&self, engine_name: &str) -> bool {
        if self.fold {
            self.text.eq_ignore_ascii_case(engine_name)
        } else if !self.quoted {
            self.text.to_ascii_lowercase() == engine_name
        } else {
            self.text == engine_name
        }
    }
}

/// One reference of a statement to a column.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Ref {
    /// A column, with the qualifier it was written with.
    Column(Option<Name>, Name),
    /// Every column of a table or alias (`t.*`, `*`).
    Whole(Option<Name>),
}

/// The references of a part of a statement.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Refs {
    refs: Vec<Ref>,
}

/// An item of the select list of the top-level `SELECT`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Item {
    /// `*` or `t.*`: one or more result columns, each a plain column.
    Wildcard,
    Expr(Refs),
}

/// What the server reads from the text of one statement: the column references, the select list
/// of the top-level `SELECT`, the tables and their aliases. See the module docs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Footprint {
    fold: bool,
    /// Every reference of the statement.
    all: Refs,
    /// The items of the top-level select list; `None` when the statement has none, or a set
    /// operation makes the columns come from more than one select list.
    items: Option<Vec<Item>>,
    /// The tables that the statement names (words that are table names of the [`ClassMap`] are
    /// found at resolve time; these are the names written in a table position).
    table_words: Vec<Name>,
    /// Alias -> what it stands for (`Some(table name)`, `None` for a subquery or a CTE).
    aliases: Vec<(Name, Option<Name>)>,
    /// Aliases with a column list (`people p(a, b)`): the alias, its table and the new column
    /// names. The names map to the table's columns by position, which the server does not know,
    /// so each counts as the strictest column of the table (review-Q-2-2 P-4).
    alias_lists: Vec<(Name, Name, Vec<Name>)>,
    /// `INSERT INTO t` without a column list (also `DEFAULT VALUES`), or `MERGE ... INSERT
    /// VALUES`: every column of `t` is written.
    insert_all: Option<Name>,
    explain: bool,
    destructive: bool,
    destructive_reasons: Vec<crate::databases::access::approvals::ApprovalReason>,
    writes: bool,
    /// A view definition ([`Footprint::of_view`]) whose columns may come from another select list
    /// than the first: a subquery, a `WITH` or a set operation.
    derived: bool,
    /// A view definition that is `select * from ...` and gives its columns no names of its own.
    star: bool,
    /// A view definition ([`Footprint::of_view`]).
    view: bool,
    /// The tables that a view definition reads under their own name (`FROM people`).
    bare_tables: Vec<Name>,
    /// The tables that a view definition reads. Such a name in an expression can be the whole row,
    /// also when a column has the name too.
    row_tables: HashSet<String>,
}

/// Words that are never a column or an alias in the statements of the query API.
const RESERVED: &[&str] = &[
    "ALL",
    "ANALYSE",
    "ANALYZE",
    "AND",
    "ANY",
    "ARRAY",
    "AS",
    "ASC",
    "ASYMMETRIC",
    "AT",
    "BETWEEN",
    "BOTH",
    "BY",
    "CASE",
    "CAST",
    "COLLATE",
    "CONFLICT",
    "CROSS",
    "CURRENT",
    "CURRENT_CATALOG",
    "CURRENT_DATE",
    "CURRENT_ROLE",
    "CURRENT_SCHEMA",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "CURRENT_USER",
    "DEFAULT",
    "DELETE",
    "DESC",
    "DISTINCT",
    "DO",
    "ELSE",
    "END",
    "ESCAPE",
    "EXCEPT",
    "EXCLUDE",
    "EXISTS",
    "EXPLAIN",
    "FALSE",
    "FETCH",
    "FILTER",
    "FIRST",
    "FOLLOWING",
    "FOR",
    "FROM",
    "FULL",
    "GLOB",
    "GROUP",
    "GROUPS",
    "HAVING",
    "ILIKE",
    "IN",
    "INNER",
    "INSERT",
    "INTERSECT",
    "INTERVAL",
    "INTO",
    "IS",
    "ISNULL",
    "JOIN",
    "KEY",
    "LAST",
    "LATERAL",
    "LEADING",
    "LEFT",
    "LIKE",
    "LIMIT",
    "LOCALTIME",
    "LOCALTIMESTAMP",
    "LOCKED",
    "MATCH",
    "MATCHED",
    "MATERIALIZED",
    "MERGE",
    "NATURAL",
    "NEXT",
    "NO",
    "NOT",
    "NOTHING",
    "NOTNULL",
    "NOWAIT",
    "NULL",
    "NULLS",
    "OF",
    "OFFSET",
    "ON",
    "ONLY",
    "OR",
    "ORDER",
    "OTHERS",
    "OUTER",
    "OVER",
    "OVERLAPS",
    "PARTITION",
    "PRECEDING",
    "PRECISION",
    "RANGE",
    "RECURSIVE",
    "REGEXP",
    "RETURNING",
    "RIGHT",
    "ROW",
    "ROWS",
    "SELECT",
    "SESSION_USER",
    "SET",
    "SHARE",
    "SIMILAR",
    "SKIP",
    "SOME",
    "SYMMETRIC",
    "TABLE",
    "THEN",
    "TIES",
    "TO",
    "TRAILING",
    "TRUE",
    "TRUNCATE",
    "UNBOUNDED",
    "UNION",
    "UNKNOWN",
    "UPDATE",
    "USER",
    "USING",
    "VALUES",
    "VARYING",
    "WHEN",
    "WHERE",
    "WINDOW",
    "WITH",
    "WITHIN",
    "WITHOUT",
];

/// Words that end the select list of a `SELECT` (at the same depth).
const AFTER_SELECT_LIST: &[&str] = &[
    "FROM",
    "WHERE",
    "GROUP",
    "HAVING",
    "ORDER",
    "LIMIT",
    "OFFSET",
    "UNION",
    "INTERSECT",
    "EXCEPT",
    "WINDOW",
    "FETCH",
    "FOR",
    "INTO",
];

/// Words that cannot be the alias of a table (they start the next clause).
const NOT_AN_ALIAS: &[&str] = &[
    "WHERE",
    "JOIN",
    "LEFT",
    "RIGHT",
    "INNER",
    "FULL",
    "CROSS",
    "NATURAL",
    "ON",
    "USING",
    "GROUP",
    "ORDER",
    "LIMIT",
    "OFFSET",
    "UNION",
    "INTERSECT",
    "EXCEPT",
    "SET",
    "VALUES",
    "RETURNING",
    "WINDOW",
    "HAVING",
    "FETCH",
    "FOR",
    "DEFAULT",
    "SELECT",
    "LATERAL",
    "TABLESAMPLE",
    "WHEN",
    "THEN",
    "AND",
    "OR",
    "AS",
    "WITH",
    "DO",
    "OUTER",
    "INDEXED",
    "NOT",
];

/// Schemas whose names a statement may write (`pg_catalog.x`, ...): never the database's own
/// columns.
const SYSTEM_SCHEMAS: &[&str] = &["pg_catalog", "information_schema", "extensions", "temp"];

fn dialect(engine: EngineKind) -> Box<dyn Dialect> {
    match engine {
        EngineKind::Postgres => Box::new(PostgreSqlDialect {}),
        EngineKind::Sqlite => Box::new(SQLiteDialect {}),
    }
}

/// A significant token: whitespace and comments left out.
#[derive(Clone, Debug, PartialEq)]
enum T {
    /// An unquoted word, upper case for keyword checks, with its text.
    Word(String, String),
    /// A quoted name.
    Quoted(String),
    LParen,
    RParen,
    Comma,
    Period,
    Star,
    DoubleColon,
    SemiColon,
    /// A literal or a parameter.
    Lit,
    /// `=>` or `:=` after the name of an argument.
    Arg,
    /// `]`, the end of a value.
    RBracket,
    /// Any other token (operators).
    Other,
}

impl T {
    fn kw(&self) -> Option<&str> {
        match self {
            T::Word(up, _) => Some(up.as_str()),
            _ => None,
        }
    }

    fn is_kw(&self, k: &str) -> bool {
        self.kw() == Some(k)
    }

    fn name(&self, fold: bool) -> Option<Name> {
        match self {
            T::Word(_, text) => Some(Name {
                text: text.clone(),
                quoted: false,
                fold,
            }),
            T::Quoted(text) => Some(Name {
                text: text.clone(),
                quoted: true,
                fold,
            }),
            _ => None,
        }
    }

    fn is_name(&self) -> bool {
        matches!(self, T::Word(..) | T::Quoted(_))
    }
}

fn tokens(engine: EngineKind, sql: &str) -> Option<Vec<T>> {
    let dialect = dialect(engine);
    let raw = Tokenizer::new(&*dialect, sql).tokenize().ok()?;
    Some(
        raw.into_iter()
            .filter(|t| !matches!(t, Token::Whitespace(_) | Token::EOF))
            .map(|t| match t {
                Token::Word(w) => match w.quote_style {
                    None => T::Word(w.value.to_ascii_uppercase(), w.value),
                    Some(_) => T::Quoted(w.value),
                },
                Token::LParen => T::LParen,
                Token::RParen => T::RParen,
                Token::Comma => T::Comma,
                Token::Period => T::Period,
                Token::Mul => T::Star,
                Token::DoubleColon => T::DoubleColon,
                Token::SemiColon => T::SemiColon,
                Token::Number(..)
                | Token::SingleQuotedString(_)
                | Token::DoubleQuotedString(_)
                | Token::DollarQuotedString(_)
                | Token::NationalStringLiteral(_)
                | Token::EscapedStringLiteral(_)
                | Token::UnicodeStringLiteral(_)
                | Token::HexStringLiteral(_)
                | Token::SingleQuotedByteStringLiteral(_)
                | Token::Placeholder(_) => T::Lit,
                Token::RArrow | Token::Assignment => T::Arg,
                Token::RBracket => T::RBracket,
                _ => T::Other,
            })
            .collect(),
    )
}

/// The paren depth before each token.
fn depths(ts: &[T]) -> Vec<i32> {
    let mut d = 0;
    ts.iter()
        .map(|t| {
            let here = d;
            match t {
                T::LParen => d += 1,
                T::RParen => d -= 1,
                _ => {}
            }
            here
        })
        .collect()
}

/// The index after a balanced group that starts at `i` (`ts[i]` is `(`).
fn skip_group(ts: &[T], i: usize) -> usize {
    let mut d = 0;
    let mut j = i;
    while j < ts.len() {
        match ts[j] {
            T::LParen => d += 1,
            T::RParen => {
                d -= 1;
                if d == 0 {
                    return j + 1;
                }
            }
            _ => {}
        }
        j += 1;
    }
    ts.len()
}

/// The most views, and the most text of definitions, that one public query reads: the engine sends
/// no more, and [`ClassMap::restrict_views`] checks no more.
pub const VIEW_LIMITS: ViewLimits = ViewLimits {
    views: 64,
    bytes: 256 * 1024,
};

/// Words that a stored view definition writes without a quote and that are no column: the later
/// words of a type name (`character varying`, `timestamp without time zone`) and the fields of
/// `EXTRACT`. Not in [`RESERVED`]: a statement of a caller may have columns of these names.
const DEFINITION_WORDS: &[&str] = &[
    "CENTURY",
    "DAY",
    "DECADE",
    "DOW",
    "DOY",
    "EPOCH",
    "HOUR",
    "ISODOW",
    "ISOYEAR",
    "MICROSECONDS",
    "MILLENNIUM",
    "MILLISECONDS",
    "MINUTE",
    "MONTH",
    "QUARTER",
    "SECOND",
    "TIME",
    "VARYING",
    "WEEK",
    "WITHOUT",
    "YEAR",
    "ZONE",
];

impl Footprint {
    /// The footprint of the query of a view, from the definition as the engine keeps it
    /// ([`ViewDefinition::sql`]: the query, or the whole `CREATE VIEW ... AS` statement).
    fn of_view(engine: EngineKind, sql: &str, tables: &ClassMap) -> Footprint {
        let fold = engine == EngineKind::Sqlite;
        let mut ts = tokens(engine, sql).unwrap_or_default();
        let mut renames = false;
        if ts.first().is_some_and(|t| t.is_kw("CREATE")) {
            let depth = depths(&ts);
            let body = (0..ts.len())
                .find(|&i| depth[i] == 0 && ts[i].is_kw("AS"))
                .map_or(ts.len(), |i| i + 1);
            // `CREATE VIEW v (a, b) AS`: the columns have names of their own.
            renames = ts.drain(..body).any(|t| t == T::LParen);
        }
        // SQLite takes `people.'email'` for a column; the reader sees a literal.
        let literal_name = ts.windows(2).any(|w| w == [T::Period, T::Lit]);
        if ts.is_empty() || literal_name {
            // Not readable: every column counts as restricted.
            return Footprint {
                fold,
                derived: true,
                all: Refs {
                    refs: vec![Ref::Whole(None)],
                },
                ..Footprint::default()
            };
        }
        let mut f = Footprint {
            fold,
            view: true,
            derived: ts.iter().filter(|t| t.is_kw("SELECT")).count() != 1
                || function_in_from(&ts, fold),
            ..Footprint::default()
        };
        f.read_names(&ts, tables);
        let from = ts.iter().position(|t| t.is_kw("FROM"));
        f.row_tables = (from.unwrap_or(ts.len())..ts.len())
            .filter(|&i| ts[i - 1] != T::Period && ts.get(i + 1) != Some(&T::Period))
            .filter_map(|i| tables.table_name(&ts[i].name(fold)?))
            .collect();
        f.all = f.refs_in(&ts, tables);
        f.items = f.select_list(&ts, tables);
        let no_column = |r: &Ref| {
            matches!(r, Ref::Column(None, c) if !c.quoted
                && DEFINITION_WORDS.contains(&c.text.to_ascii_uppercase().as_str())
                && !tables.has_column(c))
        };
        f.star = !renames && f.items.as_deref() == Some(&[Item::Wildcard]);
        f.all.refs.retain(|r| !no_column(r));
        for item in f.items.iter_mut().flatten() {
            if let Item::Expr(refs) = item {
                refs.refs.retain(|r| !no_column(r));
            }
        }
        f
    }

    /// Whether the statement names a restricted column (or one that the server does not know)
    /// anywhere. The columns of a subquery or a `WITH` query do not count by themselves: what they
    /// are computed from is in the statement too.
    fn reads_restricted(&self, tables: &ClassMap) -> bool {
        let only_derived = |q: &Name| {
            tables.table_name(q).is_none()
                && self.is_alias(q)
                && self.aliased(q).all(|table| table.is_none())
        };
        self.all.refs.iter().any(|r| match r {
            Ref::Column(Some(q), _) if only_derived(q) => false,
            other => self.class_of(other, tables) != DataClass::Normal,
        })
    }

    /// Reads the footprint of one statement in the dialect of `engine`. A statement that does
    /// not tokenize gives an empty footprint with every class unknown (the statement rules
    /// refuse it before).
    pub fn of(engine: EngineKind, sql: &str, tables: &ClassMap) -> Footprint {
        let fold = engine == EngineKind::Sqlite;
        let Some(ts) = tokens(engine, sql) else {
            return Footprint {
                fold,
                all: Refs {
                    refs: vec![Ref::Whole(None)],
                },
                ..Footprint::default()
            };
        };
        let mut f = Footprint {
            fold,
            ..Footprint::default()
        };
        f.read_names(&ts, tables);
        f.all = f.refs_in(&ts, tables);
        f.items = f.select_list(&ts, tables);
        f.explain = ts.first().is_some_and(|t| t.is_kw("EXPLAIN"));
        let is_column = |t: &T| t.name(fold).is_some_and(|n| tables.has_column(&n));
        f.destructive_reasons = destructive_reasons(&ts, fold, &is_column);
        use crate::databases::access::approvals::ApprovalReason;
        let deletes = ts
            .windows(2)
            .any(|w| w[0].is_kw("THEN") && w[1].is_kw("DELETE"));
        let updates = ts
            .windows(3)
            .any(|w| w[0].is_kw("THEN") && w[1].is_kw("UPDATE") && w[2].is_kw("SET"));
        for (there, reason) in [
            (deletes, ApprovalReason::DeleteWithoutWhere),
            (updates, ApprovalReason::UpdateWithoutWhere),
        ] {
            if there
                && !f.destructive_reasons.contains(&reason)
                && merge_needs_approval(engine, sql, reason, &is_column)
            {
                f.destructive_reasons.push(reason);
            }
        }
        f.destructive = !f.destructive_reasons.is_empty();
        f.writes = writes(&ts);
        f.insert_all = insert_all(&ts, fold);
        f
    }

    /// Finds the table words, the aliases and the CTE names.
    fn read_names(&mut self, ts: &[T], tables: &ClassMap) {
        let fold = self.fold;
        for i in 0..ts.len() {
            let Some(name) = ts[i].name(fold) else {
                continue;
            };
            let prev = i.checked_sub(1).map(|p| &ts[p]);
            let next = ts.get(i + 1);
            // A CTE: `WITH name AS (`, `, name AS (`, also with a column list
            // (`name (a, b) AS (`) or `[NOT] MATERIALIZED`.
            let as_at = if matches!(next, Some(T::LParen)) {
                skip_group(ts, i + 1)
            } else {
                i + 1
            };
            let mut body = as_at + 1;
            while ts
                .get(body)
                .is_some_and(|t| t.is_kw("NOT") || t.is_kw("MATERIALIZED"))
            {
                body += 1;
            }
            let cte = prev
                .is_some_and(|p| matches!(p, T::Comma) || p.is_kw("WITH") || p.is_kw("RECURSIVE"))
                && ts.get(as_at).is_some_and(|t| t.is_kw("AS"))
                && matches!(ts.get(body), Some(T::LParen));
            if cte && !ts[i].kw().is_some_and(|k| RESERVED.contains(&k)) {
                self.aliases.push((name, None));
                continue;
            }
            let is_table = tables.table_name(&name).is_some()
                && !matches!(next, Some(T::Period))
                && !matches!(prev, Some(T::Period));
            if !is_table {
                continue;
            }
            self.table_words.push(name.clone());
            // An alias: `t a`, `t AS a`.
            let mut j = i + 1;
            if ts.get(j).is_some_and(|t| t.is_kw("AS")) {
                j += 1;
            }
            if let Some(alias) = ts.get(j).and_then(|t| alias_name(t, fold)) {
                if matches!(ts.get(j + 1), Some(T::LParen)) {
                    let end = skip_group(ts, j + 1);
                    let cols = ts[j + 2..end.saturating_sub(1).max(j + 2)]
                        .iter()
                        .filter_map(|t| t.name(fold))
                        .collect();
                    self.alias_lists.push((alias.clone(), name.clone(), cols));
                }
                self.aliases.push((alias, Some(name)));
            } else if self.view
                && prev.is_some_and(|p| {
                    matches!(p, T::Comma | T::LParen)
                        || p.kw().is_some_and(|k| TABLE_POSITION.contains(&k))
                })
            {
                self.bare_tables.push(name);
            }
        }
        // Aliases of subqueries: `) a`, `) AS a`.
        for i in 0..ts.len() {
            if ts[i] != T::RParen {
                continue;
            }
            let mut j = i + 1;
            let had_as = ts.get(j).is_some_and(|t| t.is_kw("AS"));
            if had_as {
                j += 1;
            }
            // `CAST(x AS t)` is `)` after; `(...) AS (` is a CTE body. In a view, `f(x) t(a)` in the
            // `FROM` names the result of a function ([`function_in_from`]).
            if let Some(alias) = ts.get(j).and_then(|t| alias_name(t, fold))
                && (self.view || !matches!(ts.get(j + 1), Some(T::LParen)))
            {
                self.aliases.push((alias, None));
            }
        }
    }

    /// Whether `name` is a table of the statement or an alias (of a table, a subquery or a CTE).
    fn is_relation(&self, name: &Name, tables: &ClassMap) -> bool {
        self.alias(name).is_some() || tables.table_name(name).is_some()
    }

    /// The table that `name` (a table or an alias) stands for, if it is a table.
    fn relation_table(&self, name: &Name, tables: &ClassMap) -> Option<String> {
        match self.alias(name) {
            Some(t) => t.as_ref().and_then(|n| tables.table_name(n)),
            None => tables.table_name(name),
        }
    }

    /// The table of an alias with a column list whose list holds `column`, or whose alias is
    /// `qualifier` (see `alias_lists`).
    fn renamed_table(
        &self,
        qualifier: Option<&Name>,
        column: &Name,
        tables: &ClassMap,
    ) -> Option<String> {
        self.alias_lists.iter().find_map(|(alias, table, cols)| {
            let hit = match qualifier {
                Some(q) => q.same(alias),
                None => cols.iter().any(|c| c.same(column)),
            };
            if hit { tables.table_name(table) } else { None }
        })
    }

    fn alias(&self, name: &Name) -> Option<&Option<Name>> {
        self.aliases
            .iter()
            .find(|(a, _)| a.same(name))
            .map(|(_, t)| t)
    }

    fn is_alias(&self, name: &Name) -> bool {
        self.aliased(name).next().is_some()
    }

    /// What the aliases with this name stand for: more than one when a subquery uses the name again.
    fn aliased<'a>(&'a self, name: &'a Name) -> impl Iterator<Item = &'a Option<Name>> {
        self.aliases
            .iter()
            .filter(|(a, _)| a.same(name))
            .map(|(_, t)| t)
    }

    /// The column references in `ts` (see the module docs).
    fn refs_in(&self, ts: &[T], tables: &ClassMap) -> Refs {
        let mut refs = Vec::new();
        let mut i = 0;
        while i < ts.len() {
            let t = &ts[i];
            let prev = i.checked_sub(1).map(|p| &ts[p]);
            let next = ts.get(i + 1);
            if *t == T::Star && matches!(prev, Some(T::Comma) | None)
                || *t == T::Star
                    && prev.is_some_and(|p| {
                        p.is_kw("SELECT")
                            || p.is_kw("DISTINCT")
                            || p.is_kw("ALL")
                            || p.is_kw("RETURNING")
                    })
            {
                refs.push(Ref::Whole(None));
                i += 1;
                continue;
            }
            if !t.is_name() {
                i += 1;
                continue;
            }
            // Functional notation (review-Q-2-2 P-3): Postgres reads `email(p)` as `p.email`
            // when `p` is a table or an alias, and calls a function `f(p)` with the whole row.
            if matches!(next, Some(T::LParen))
                && !matches!(prev, Some(T::DoubleColon))
                && !prev.is_some_and(|p| p.is_kw("AS"))
                && ts.get(i + 2).is_some_and(T::is_name)
                && matches!(ts.get(i + 3), Some(T::RParen))
                && let Some(arg) = ts[i + 2].name(self.fold)
                && self.is_relation(&arg, tables)
            {
                let func = t.name(self.fold).expect("a name");
                let column = self
                    .relation_table(&arg, tables)
                    .is_some_and(|table| tables.column_names(&table).any(|(c, _)| func.matches(c)));
                refs.push(if column {
                    Ref::Column(Some(arg), func)
                } else {
                    Ref::Whole(Some(arg))
                });
                i += 4;
                continue;
            }
            // A type after `::`, an alias after `AS`, a function name.
            if matches!(prev, Some(T::DoubleColon))
                || prev.is_some_and(|p| p.is_kw("AS"))
                || matches!(next, Some(T::LParen))
            {
                i += 1;
                continue;
            }
            let name = t.name(self.fold).expect("a name");
            // A reserved word, unless a column of the database has that name (Postgres allows
            // non-reserved keywords such as `key` or `first` as column names).
            if t.kw().is_some_and(|k| RESERVED.contains(&k)) && !tables.has_column(&name) {
                i += 1;
                continue;
            }
            // A qualified name: `q.c`, `q.*`, `s.t.c`.
            if matches!(next, Some(T::Period)) {
                if SYSTEM_SCHEMAS
                    .iter()
                    .any(|s| name.text.eq_ignore_ascii_case(s))
                {
                    // Skip the whole chain.
                    let mut j = i + 1;
                    while matches!(ts.get(j), Some(T::Period)) && ts.get(j + 1).is_some() {
                        j += 2;
                    }
                    i = j;
                    continue;
                }
                match ts.get(i + 2) {
                    Some(T::Star) => {
                        refs.push(Ref::Whole(Some(name)));
                        i += 3;
                    }
                    Some(c) if c.is_name() => {
                        // `s.t.c`: the last two parts.
                        if matches!(ts.get(i + 3), Some(T::Period))
                            && ts.get(i + 4).is_some_and(T::is_name)
                        {
                            let q = c.name(self.fold).expect("a name");
                            let col = ts[i + 4].name(self.fold).expect("a name");
                            refs.push(Ref::Column(Some(q), col));
                            i += 5;
                        } else {
                            refs.push(Ref::Column(Some(name), c.name(self.fold).expect("a name")));
                            i += 3;
                        }
                    }
                    _ => i += 2,
                }
                continue;
            }
            // A table, an alias or a CTE name; else a column.
            // In a view, `people AS mark` in the select list is the row too (Kimi's re-check of
            // PRIV-1); `FROM people AS p` stays a table.
            let expression = in_expression(ts, i)
                || (self.view
                    && next.is_some_and(|t| t.is_kw("AS"))
                    && in_expression(&ts[..=i], i));
            let is_table = tables.table_name(&name).is_some() && !tables.has_column(&name);
            if is_table || self.alias(&name).is_some() {
                // A table or alias in an expression is its whole row (`p::text`,
                // `row_to_json(p)`, `select p`): every column of it (review-Q-2-2 P-3, P-4).
                if expression {
                    refs.push(Ref::Whole(Some(name)));
                }
                i += 1;
                continue;
            }
            // A column named like a table counts as both (stricter). `people::text` in a view is the
            // row of `people`, unless `people` has a column `people` (Kimi review of PRIV-1,
            // finding 2).
            if expression
                && tables
                    .table_name(&name)
                    .is_some_and(|t| self.row_tables.contains(&t))
            {
                refs.push(Ref::Whole(Some(name.clone())));
            }
            refs.push(Ref::Column(None, name));
            i += 1;
        }
        Refs { refs }
    }

    /// The items of the select list of the top-level `SELECT` (after a `WITH`), or `None`.
    fn select_list(&self, ts: &[T], tables: &ClassMap) -> Option<Vec<Item>> {
        let depth = depths(ts);
        let mut i = 0;
        // `WITH [RECURSIVE] name [(cols)] AS [NOT] [MATERIALIZED] ( ... ) [, ...]`.
        if ts.first()?.is_kw("WITH") {
            i = 1;
            loop {
                while i < ts.len() && ts[i] != T::LParen {
                    i += 1;
                }
                // A column list `name (a, b) AS (...)`: skip it and look for the body.
                let after = skip_group(ts, i);
                if ts.get(after).is_some_and(|t| t.is_kw("AS")) {
                    i = after;
                    continue;
                }
                i = after;
                if matches!(ts.get(i), Some(T::Comma)) {
                    i += 1;
                    continue;
                }
                break;
            }
        }
        if !ts.get(i)?.is_kw("SELECT") || depth[i] != 0 {
            return None;
        }
        // A set operation at depth 0 anywhere after: the columns come from several lists.
        if ts[i..].iter().zip(&depth[i..]).any(|(t, d)| {
            *d == 0 && (t.is_kw("UNION") || t.is_kw("INTERSECT") || t.is_kw("EXCEPT"))
        }) {
            return None;
        }
        i += 1;
        if ts.get(i).is_some_and(|t| t.is_kw("ALL")) {
            i += 1;
        } else if ts.get(i).is_some_and(|t| t.is_kw("DISTINCT")) {
            i += 1;
            if ts.get(i).is_some_and(|t| t.is_kw("ON")) && matches!(ts.get(i + 1), Some(T::LParen))
            {
                i = skip_group(ts, i + 1);
            }
        }
        let start = i;
        let mut end = ts.len();
        for j in start..ts.len() {
            if depth[j] == 0
                && (ts[j].kw().is_some_and(|k| AFTER_SELECT_LIST.contains(&k))
                    || ts[j] == T::SemiColon)
            {
                end = j;
                break;
            }
        }
        let mut items = Vec::new();
        let mut item_start = start;
        for j in start..=end {
            if j == end || (ts[j] == T::Comma && depth[j] == 0) {
                let part = &ts[item_start..j];
                items.push(self.item(part, tables));
                item_start = j + 1;
            }
        }
        Some(items)
    }

    fn item(&self, part: &[T], tables: &ClassMap) -> Item {
        match part {
            [T::Star] => return Item::Wildcard,
            [q, T::Period, T::Star] if q.is_name() => return Item::Wildcard,
            _ => {}
        }
        // A trailing alias: `expr AS a`, or `expr a` after a name, a literal or `)`.
        let mut body = part;
        if let [rest @ .., last] = part
            && last.is_name()
            && !last.kw().is_some_and(|k| RESERVED.contains(&k))
            && let [.., before] = rest
            && (before.is_name() || matches!(before, T::RParen | T::Lit))
            && !before
                .kw()
                .is_some_and(|k| RESERVED.contains(&k) && k != "AS")
        {
            body = if before.is_kw("AS") {
                &rest[..rest.len() - 1]
            } else {
                rest
            };
        }
        Item::Expr(self.refs_in(body, tables))
    }

    /// The class of one reference.
    fn class_of(&self, r: &Ref, tables: &ClassMap) -> DataClass {
        // The server does not follow the scopes of a view, so a name that stands for more than one
        // relation there counts as the strictest of them.
        if self.view
            && let Ref::Column(Some(q), _) | Ref::Whole(Some(q)) = r
            && let targets = self
                .aliased(q)
                .map(Option::as_ref)
                .chain(self.bare_tables.iter().filter(|t| t.same(q)).map(Some))
                .collect::<Vec<_>>()
            && targets.len() > 1
        {
            let one = |target: Option<&Name>| {
                let table = target.and_then(|n| tables.table_name(n));
                match (table, r) {
                    (Some(t), Ref::Column(_, c)) => tables
                        .column_names(&t)
                        .find(|(col, _)| c.matches(col))
                        .map_or(DataClass::Personal, |(_, class)| class),
                    (Some(t), Ref::Whole(_)) => tables.whole_table(&t),
                    (None, _) => DataClass::Personal,
                }
            };
            return targets
                .into_iter()
                .map(one)
                .fold(DataClass::Normal, stricter);
        }
        let resolve_table = |q: &Name| -> Option<Option<String>> {
            // Some(Some(table)): a table; Some(None): a subquery or CTE; None: unknown.
            if let Some(t) = self.alias(q) {
                return Some(t.as_ref().and_then(|n| tables.table_name(n)));
            }
            tables.table_name(q).map(Some)
        };
        let named_tables: HashSet<String> = self
            .table_words
            .iter()
            .filter_map(|n| tables.table_name(n))
            .collect();
        let by_name = |c: &Name| -> DataClass {
            let mut hit: Option<DataClass> = None;
            for t in &named_tables {
                for (col, class) in tables.column_names(t) {
                    if c.matches(col) {
                        hit = Some(hit.map_or(class, |h| stricter(h, class)));
                    }
                }
            }
            hit.unwrap_or(DataClass::Personal)
        };
        // A column of an alias with a column list: the strictest column of its table.
        if let Ref::Column(q, c) = r
            && let Some(table) = self.renamed_table(q.as_ref(), c, tables)
        {
            let base = match q {
                Some(_) => DataClass::Normal,
                None => by_name(c),
            };
            return stricter(base, tables.whole_table(&table));
        }
        match r {
            Ref::Column(Some(q), c) => match resolve_table(q) {
                Some(Some(table)) => tables
                    .column_names(&table)
                    .find(|(col, _)| c.matches(col))
                    .map(|(_, class)| class)
                    .unwrap_or(DataClass::Personal),
                // A subquery's column or an unknown qualifier: by name, at least personal.
                _ => stricter(by_name(c), DataClass::Personal),
            },
            Ref::Column(None, c) => by_name(c),
            Ref::Whole(Some(q)) => match resolve_table(q) {
                Some(Some(table)) => tables.whole_table(&table),
                _ => named_tables
                    .iter()
                    .map(|t| tables.whole_table(t))
                    .fold(DataClass::Personal, stricter),
            },
            Ref::Whole(None) => named_tables
                .iter()
                .map(|t| tables.whole_table(t))
                .fold(DataClass::Normal, stricter)
                .max_personal_if(named_tables.is_empty()),
        }
    }

    /// The strictest class of `refs`; `normal` when there is none.
    fn class_of_refs(&self, refs: &Refs, tables: &ClassMap) -> DataClass {
        refs.refs
            .iter()
            .map(|r| self.class_of(r, tables))
            .fold(DataClass::Normal, stricter)
    }

    /// The class of the whole statement: every column it names, at least `personal`.
    pub fn statement_class(&self, tables: &ClassMap) -> DataClass {
        stricter(self.class_of_refs(&self.all, tables), DataClass::Personal)
    }

    /// The class of each result column whose source the engine does not name, for a result of
    /// `n` columns: by its item of the select list when the server can tell which one it is,
    /// else [`Footprint::statement_class`]. `EXPLAIN` is `normal`.
    pub fn column_classes(&self, n: usize, tables: &ClassMap) -> Vec<DataClass> {
        if self.explain {
            return vec![DataClass::Normal; n];
        }
        let fallback = self.statement_class(tables);
        let Some(items) = &self.items else {
            return vec![fallback; n];
        };
        let wildcards = items.iter().filter(|i| **i == Item::Wildcard).count();
        let exprs = items.len() - wildcards;
        let per_item: Vec<DataClass> = match wildcards {
            0 if items.len() == n => items
                .iter()
                .map(|i| match i {
                    Item::Expr(r) => self.class_of_refs(r, tables),
                    Item::Wildcard => fallback,
                })
                .collect(),
            1 if n >= exprs => {
                let expand = n - exprs;
                let mut v = Vec::with_capacity(n);
                for i in items {
                    match i {
                        Item::Expr(r) => v.push(self.class_of_refs(r, tables)),
                        Item::Wildcard => v.extend(std::iter::repeat_n(fallback, expand)),
                    }
                }
                v
            }
            _ => vec![fallback; n],
        };
        per_item
    }

    /// The strictest class of the columns that a write reads or writes (module docs), or
    /// `normal` when it names none.
    pub fn write_class(&self, tables: &ClassMap) -> DataClass {
        let mut class = self.class_of_refs(&self.all, tables);
        if let Some(t) = &self.insert_all {
            let whole = tables
                .table_name(t)
                .map_or(DataClass::Personal, |t| tables.whole_table(&t));
            class = stricter(class, whole);
        }
        class
    }

    /// `TRUNCATE`, or a `DELETE` or `UPDATE` without `WHERE` (module docs).
    pub fn destructive(&self) -> bool {
        self.destructive
    }

    /// Why [`Self::destructive`] is true (`truncate`, `delete_without_where`,
    /// `update_without_where`), in order of appearance without duplicates (card A-2W).
    pub fn destructive_reasons(&self) -> &[crate::databases::access::approvals::ApprovalReason] {
        &self.destructive_reasons
    }

    /// Whether the statement changes rows anywhere: `INSERT`, `UPDATE`, `DELETE`, `MERGE` or
    /// `TRUNCATE`, also inside a `WITH` (the statement rules classify a query with a
    /// data-modifying `WITH` as a read).
    pub fn writes(&self) -> bool {
        self.writes
    }

    /// The number of different table names in table positions (card V-1b: the public path caps
    /// it, because the class of each reference looks at every column of every named table).
    pub fn distinct_tables(&self) -> usize {
        // A quoted Postgres name is its own table (`"Abc"` is not `"abc"`: Kimi re-check 6 of
        // V-1b, finding 3); other names fold.
        self.table_words
            .iter()
            .map(|n| {
                if n.quoted && !n.fold {
                    n.text.clone()
                } else {
                    n.text.to_ascii_lowercase()
                }
            })
            .collect::<HashSet<_>>()
            .len()
    }

    /// Whether a public-schema read query (card V-1b, hardened in PUBQ-2 / T-249) references any
    /// `personal`, `secret` or unconfirmed column outside a plain top-level `SELECT` column
    /// projection (`col`, `t.col`, `col AS alias`, `*`, `t.*`).
    ///
    /// Delegates to the scoped `sqlparser` AST validator ([`super::public_ast`]), which works
    /// identically on Postgres and SQLite.
    pub fn public_query_uses_hidden_column(
        &self,
        engine: EngineKind,
        sql: &str,
        tables: &ClassMap,
    ) -> bool {
        super::public_ast::uses_hidden_column_ast(engine, sql, tables)
    }
}

trait MaxPersonal {
    fn max_personal_if(self, cond: bool) -> Self;
}

impl MaxPersonal for DataClass {
    fn max_personal_if(self, cond: bool) -> Self {
        if cond {
            stricter(self, DataClass::Personal)
        } else {
            self
        }
    }
}

/// Words after which a name is a table (or a CTE), not an expression.
const TABLE_POSITION: &[&str] = &[
    "FROM", "JOIN", "UPDATE", "INTO", "ONLY", "TABLE", "LATERAL", "USING", "TRUNCATE", "VIEW",
    "EXISTS", "ANALYZE", "VACUUM",
];

/// Words that start a clause, for [`in_expression`].
const CLAUSES: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "GROUP",
    "ORDER",
    "HAVING",
    "SET",
    "ON",
    "USING",
    "RETURNING",
    "VALUES",
    "LIMIT",
    "OFFSET",
    "JOIN",
    "WINDOW",
    "WHEN",
    "THEN",
];

/// Whether the table or alias name at `i` stands in an expression (its whole row), not in a
/// table position: not after `FROM`, `JOIN`, `UPDATE`, `INTO`, `ONLY`, `TABLE`, `LATERAL`,
/// `USING` (or `TRUNCATE`, `VIEW`, `IF EXISTS`, `ANALYZE`, `VACUUM`), not after a comma of a
/// `FROM` list, not the definition of an alias (after a table name or `)`), not the name of a
/// CTE (`x AS (`).
fn in_expression(ts: &[T], i: usize) -> bool {
    let prev = i.checked_sub(1).map(|p| &ts[p]);
    let next = ts.get(i + 1);
    if next.is_some_and(|t| t.is_kw("AS")) || matches!(next, Some(T::Period)) {
        return false;
    }
    match prev {
        // The start of a select item (the footprint reads items one by one).
        None => true,
        Some(p) if p.kw().is_some_and(|k| TABLE_POSITION.contains(&k)) => false,
        // `people p`, `) s`: the definition of an alias.
        Some(T::RParen) => false,
        Some(p) if p.is_name() && !p.kw().is_some_and(|k| RESERVED.contains(&k)) => false,
        Some(T::Comma) => {
            // A comma of a `FROM` list, or of an expression list.
            let depth = depths(ts);
            let d = depth[i];
            let mut j = i;
            while j > 0 {
                j -= 1;
                if depth[j] < d {
                    return true;
                }
                if depth[j] == d
                    && let Some(k) = ts[j].kw()
                    && CLAUSES.contains(&k)
                {
                    return !matches!(k, "FROM" | "USING");
                }
            }
            true
        }
        Some(_) => true,
    }
}

/// Whether the `FROM` of a view with one `SELECT` calls a function (`f(p.email)`,
/// `f(p.email) t(label)`, `... WITH ORDINALITY AS t(label, n)`) or gives a name to a join. The name,
/// also the one that the function has by itself, can be that of a real table, and its columns hold
/// what the function made of its arguments (reviews of PRIV-1). A call in the condition of a join
/// (`ON lower(a.x) = b.y`) gives no columns.
fn function_in_from(ts: &[T], fold: bool) -> bool {
    const AFTER_FROM: &[&str] = &[
        "WHERE", "GROUP", "HAVING", "WINDOW", "ORDER", "LIMIT", "OFFSET", "FETCH", "FOR",
    ];
    let depth = depths(ts);
    let Some(from) = (0..ts.len()).find(|&i| depth[i] == 0 && ts[i].is_kw("FROM")) else {
        return false;
    };
    let end = (from..ts.len())
        .find(|&i| depth[i] == 0 && ts[i].kw().is_some_and(|k| AFTER_FROM.contains(&k)))
        .unwrap_or(ts.len());
    // The depth of the `ON` whose condition the reader is in.
    let mut on: Option<i32> = None;
    (from + 1..end).any(|i| {
        let mut j = i + 1;
        if on.is_some_and(|d| {
            depth[i] < d || depth[i] == d && (ts[i] == T::Comma || ts[i].is_kw("JOIN"))
        }) {
            on = None;
        }
        if ts[i].is_kw("ON") {
            on = Some(depth[i]);
        }
        let relation = matches!(ts[i - 1], T::Comma | T::LParen | T::Period)
            || ts[i - 1].kw().is_some_and(|k| TABLE_POSITION.contains(&k));
        if on.is_none() && relation && ts[i].is_name() && ts.get(j) == Some(&T::LParen) {
            return true;
        }
        if ts[i] != T::RParen {
            return false;
        }
        if ts.get(j).is_some_and(|t| t.is_kw("WITH"))
            && ts.get(j + 1).is_some_and(|t| t.is_kw("ORDINALITY"))
        {
            j += 2;
        }
        if ts.get(j).is_some_and(|t| t.is_kw("AS")) {
            j += 1;
        }
        j < end && alias_name(&ts[j], fold).is_some()
    })
}

/// A word that can be an alias.
fn alias_name(t: &T, fold: bool) -> Option<Name> {
    match t {
        T::Word(up, _)
            if NOT_AN_ALIAS.contains(&up.as_str()) || RESERVED.contains(&up.as_str()) =>
        {
            None
        }
        T::Word(..) | T::Quoted(_) => t.name(fold),
        _ => None,
    }
}

/// Why the statement is destructive: `TRUNCATE`, or a `DELETE` or `UPDATE` without a `WHERE` at
/// its own depth (not `DO UPDATE` of `ON CONFLICT`, `FOR UPDATE`, `THEN UPDATE` / `THEN DELETE`
/// of `MERGE`).
fn destructive_reasons(
    ts: &[T],
    fold: bool,
    is_column: &dyn Fn(&T) -> bool,
) -> Vec<crate::databases::access::approvals::ApprovalReason> {
    use crate::databases::access::approvals::ApprovalReason;
    let depth = depths(ts);
    let mut out = Vec::new();
    let mut push = |r: ApprovalReason| {
        if !out.contains(&r) {
            out.push(r);
        }
    };
    for (i, t) in ts.iter().enumerate() {
        let prev = i.checked_sub(1).map(|p| &ts[p]);
        if t.is_kw("TRUNCATE") {
            push(ApprovalReason::Truncate);
            continue;
        }
        let is_delete = t.is_kw("DELETE");
        let is_update = t.is_kw("UPDATE");
        if (!is_delete && !is_update)
            || prev.is_some_and(|p| {
                p.is_kw("DO")
                    || p.is_kw("FOR")
                    || p.is_kw("THEN")
                    || p.is_kw("NO")
                    || p.is_kw("KEY")
            })
        {
            continue;
        }
        // `ON DELETE CASCADE` of a schema change is not a statement.
        if prev.is_some_and(|p| p.is_kw("ON")) {
            continue;
        }
        let d = depth[i];
        let end = (i + 1..ts.len())
            .find(|&j| depth[j] < d || (ts[j] == T::RParen && depth[j] == d))
            .unwrap_or(ts.len());
        let at = |k: &str, from: usize| (from..end).find(|&j| depth[j] == d && ts[j].is_kw(k));
        let has_where = at("WHERE", i + 1).is_some_and(|w| {
            let stop = at("RETURNING", w).unwrap_or(end);
            // Other tables of the statement: `DELETE ... USING`, `UPDATE ... FROM`.
            let more = if is_delete { "USING" } else { "FROM" };
            let others = at(more, i + 1).filter(|&m| m < w);
            let name = target_name(ts, i, fold);
            let target = Target {
                // Another table with the same name (`a.t` and `b.t`): the name tells nothing.
                name: name.filter(|n| {
                    others.is_none_or(|m| {
                        !ts[m..w].iter().any(|t| exact(t, fold).as_ref() == Some(n))
                    })
                }),
                alone: others.is_none(),
                fold,
            };
            !takes_every_row(&ts[w + 1..stop], &target, is_column)
        });
        if !has_where {
            push(if is_delete {
                ApprovalReason::DeleteWithoutWhere
            } else {
                ApprovalReason::UpdateWithoutWhere
            });
        }
    }
    out
}

/// Whether a clause of a `MERGE` that deletes or updates (`reason`) has no condition on the target:
/// neither in the join (which counts for the rows that it finds) nor in its own clause.
fn merge_needs_approval(
    engine: EngineKind,
    sql: &str,
    reason: crate::databases::access::approvals::ApprovalReason,
    is_column: &(dyn Fn(&T) -> bool + Sync),
) -> bool {
    use crate::databases::access::approvals::ApprovalReason;
    use sqlparser::ast::{Expr, MergeAction, MergeClauseKind, Statement, TableFactor};

    fn collect<'a>(s: &'a Statement, merges: &mut Vec<&'a sqlparser::ast::Merge>) {
        match s {
            Statement::Merge(m) => merges.push(m),
            Statement::Explain { statement, .. } => collect(statement, merges),
            Statement::Query(q) => {
                for st in super::rules::modifying_statements(q) {
                    collect(st, merges);
                }
            }
            _ => {}
        }
    }

    super::rules::read_statements(engine, sql, |statements| {
        let mut merges = Vec::new();
        for st in statements {
            collect(st, &mut merges);
        }
        merges.is_empty()
            || merges.iter().any(|m| {
                let TableFactor::Table { name, alias, .. } = &m.table else {
                    return true;
                };
                let target = Target {
                    name: alias
                        .as_ref()
                        .map(|a| &a.name)
                        .or_else(|| name.0.last()?.as_ident())
                        .map(|id| super::rules::ident_text(engine, id)),
                    alone: false,
                    fold: engine == EngineKind::Sqlite,
                };
                let restricted = |expr: &Expr| {
                    tokens(engine, &expr.to_string())
                        .is_some_and(|ts| !takes_every_row(&ts, &target, is_column))
                };
                let join_restricts = restricted(&m.on);
                m.clauses.iter().any(|clause| {
                    let concerned = match clause.action {
                        MergeAction::Delete { .. } => reason == ApprovalReason::DeleteWithoutWhere,
                        MergeAction::Update(_) => reason == ApprovalReason::UpdateWithoutWhere,
                        _ => false,
                    };
                    concerned
                        && !(clause.clause_kind == MergeClauseKind::Matched && join_restricts)
                        && !clause.predicate.as_ref().is_some_and(restricted)
                })
            })
    })
    .unwrap_or(true)
}

/// The table that an `UPDATE` or `DELETE` changes, as its condition sees it.
struct Target {
    /// The name that a column can carry (`t.x`), as [`exact`] gives it.
    name: Option<String>,
    /// The statement reads no other table beside it: a bare name is a column of this table.
    alone: bool,
    fold: bool,
}

/// A name as the engine compares it: Postgres keeps the case of a quoted name, SQLite (`fold`)
/// ignores it.
fn exact(t: &T, fold: bool) -> Option<String> {
    match t {
        T::Word(_, text) => Some(text.to_lowercase()),
        T::Quoted(text) if fold => Some(text.to_lowercase()),
        T::Quoted(text) => Some(text.clone()),
        _ => None,
    }
}

/// The name of the table that the `UPDATE` or `DELETE` at `i` changes: its alias, or its own name
/// when it has none.
fn target_name(ts: &[T], i: usize, fold: bool) -> Option<String> {
    let text = |t: &T| exact(t, fold);
    let mut j = i + 1;
    // `UPDATE OR FAIL t` (SQLite).
    if ts.get(j).is_some_and(|t| t.is_kw("OR")) {
        j += 2;
    }
    while ts
        .get(j)
        .is_some_and(|t| t.is_kw("FROM") || t.is_kw("ONLY"))
    {
        j += 1;
    }
    // `schema.table`: the last part.
    while ts.get(j + 1) == Some(&T::Period) {
        j += 2;
    }
    let table = ts.get(j).and_then(text);
    j += 1;
    if ts.get(j) == Some(&T::Star) {
        j += 1;
    }
    let explicit = ts.get(j).is_some_and(|t| t.is_kw("AS"));
    j += usize::from(explicit);
    let alias = ts.get(j).filter(|t| {
        explicit
            || !["INDEXED", "NOT", "RETURNING", "SET", "USING", "WHERE"]
                .iter()
                .any(|k| t.is_kw(k))
    });
    // With an alias the name of the table is hidden.
    alias.and_then(text).or(table)
}

/// The words of an expression that are no column.
const CONDITION_WORDS: &[&str] = &[
    "ALL",
    "AND",
    "ANY",
    "ARRAY",
    "AS",
    "AT",
    "BETWEEN",
    "CASE",
    "CAST",
    "COLLATE",
    "CURRENT_CATALOG",
    "CURRENT_DATE",
    "CURRENT_ROLE",
    "CURRENT_SCHEMA",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "CURRENT_USER",
    "DISTINCT",
    "ELSE",
    "END",
    "ESCAPE",
    "EXISTS",
    "FALSE",
    "FROM",
    "ILIKE",
    "IN",
    "INTERVAL",
    "IS",
    "ISNULL",
    "LIKE",
    "LOCALTIME",
    "LOCALTIMESTAMP",
    "NOT",
    "NOTNULL",
    "NULL",
    "OPERATOR",
    "OR",
    "ROW",
    "SELECT",
    "SESSION_USER",
    "SIMILAR",
    "SOME",
    "SYMMETRIC",
    "SYSTEM_USER",
    "THEN",
    "TO",
    "TRUE",
    "UNKNOWN",
    "USER",
    "WHEN",
];

/// Whether the name at `i` of a condition is a word of the grammar, a type or a field, although a
/// column can have the same name (`where true` in a database with a column `"true"`). An unquoted
/// column with such a name is not seen as one, so the statement asks a person.
fn is_grammar(ts: &[T], i: usize) -> bool {
    let word = |t: &T| t.kw().is_some_and(|k| CONDITION_WORDS.contains(&k));
    // `at time zone x`, `extract(year from x)`, `collate "C"`.
    let before = |n: usize| i.checked_sub(n).map(|p| &ts[p]);
    let after = |n: usize, k: &str| before(n).is_some_and(|t| t.is_kw(k));
    if word(&ts[i])
        || after(1, "AT")
        || (after(2, "AT") && ts[i].is_kw("ZONE"))
        || after(1, "COLLATE")
        || (after(2, "EXTRACT") && before(1) == Some(&T::LParen))
    {
        return true;
    }
    // A type, also of more words: `true::double precision`, `cast(x as "t")`; the table of
    // `x in t` (SQLite).
    let mut j = i;
    while let Some(p) = j.checked_sub(1) {
        match &ts[p] {
            T::DoubleColon => return true,
            t if t.is_kw("AS") || t.is_kw("IN") => return true,
            t if t.is_name() && !word(t) => j = p,
            T::Period => j = p,
            _ => return false,
        }
    }
    false
}

/// Whether the place of the name at `i` shows that it is no column: two names in a row (`timestamp
/// with time zone '...'`, `is json object`), a name after a value (`interval '1' year`), a reserved
/// word (`between asymmetric -1 and 3`), the name of an argument (`days => 1`). Only for a bare name outside a subquery: there a clause can
/// follow a column (`t.id limit 1`).
fn is_phrase(ts: &[T], i: usize) -> bool {
    let word = |t: &T| t.kw().is_some_and(|k| CONDITION_WORDS.contains(&k));
    // An operator that is a word, beside those of the grammar.
    let operator = |t: &T| {
        ["AT", "GLOB", "MATCH", "OVERLAPS", "REGEXP", "ZONE"]
            .iter()
            .any(|k| t.is_kw(k))
    };
    let other_name = |t: Option<&T>| t.is_some_and(|t| t.is_name() && !word(t) && !operator(t));
    let before = |n: usize| i.checked_sub(n).map(|p| &ts[p]);
    let after = |n: usize, k: &str| before(n).is_some_and(|t| t.is_kw(k));
    let is = |k: &str| ts[i].is_kw(k);
    // A name after a value is an operator or a part of a call (`('a') glob x`, `null value 1`).
    let value = |t: &T| {
        matches!(t, T::Lit | T::RParen | T::RBracket)
            || t.kw().is_some_and(|k| {
                ["END", "FALSE", "NULL", "TRUE", "UNKNOWN", "USER"].contains(&k)
                    || k.starts_with("CURRENT_")
                    || k.starts_with("LOCALTIME")
                    || k.ends_with("_USER")
            })
    };
    // A value that starts after a name: the name is a part of a call (`document cast(...)`).
    let starts = |t: &T| {
        t.kw().is_some_and(|k| {
            [
                "ARRAY", "CASE", "CAST", "EXISTS", "FALSE", "INTERVAL", "NULL", "ROW", "TRUE",
                "USER",
            ]
            .contains(&k)
                || k.starts_with("CURRENT_")
                || k.ends_with("_USER")
        })
    };
    // Words that are often the name of a column.
    let common = [
        "EXCLUDE",
        "FIRST",
        "GROUPS",
        "KEY",
        "LAST",
        "LOCKED",
        "NEXT",
        "PARTITION",
        "RANGE",
        "ROWS",
        "SHARE",
    ];
    let reserved = |k: &str| RESERVED.contains(&k) && !common.contains(&k);
    ts[i].kw().is_some_and(reserved)
        || other_name(before(1))
        || other_name(ts.get(i + 1))
        || before(1).is_some_and(value)
        || ts.get(i + 1).is_some_and(starts)
        || (["XMLPARSE", "XMLSERIALIZE"].iter().any(|k| after(2, k))
            && (is("CONTENT") || is("DOCUMENT")))
        || ts.get(i + 1) == Some(&T::Arg)
        || after(1, "INTERVAL")
        || after(1, "IS")
        || (after(1, "NOT") && after(2, "IS"))
        || (after(1, "TO") && !after(2, "SIMILAR"))
        || ["NFC", "NFD", "NFKC", "NFKD"].iter().any(|k| is(k))
}

/// For each token, whether it stands where a subquery names its tables, so that a name can be a
/// schema (`from s.t`): the last clause word before it, out of closed parentheses, is `FROM`,
/// `JOIN`, `USING` or `TABLE`. An expression after a `FROM` (`extract(year from t.x)`) counts as
/// such a place too.
fn relation_places(ts: &[T]) -> Vec<bool> {
    let mut open = Vec::new();
    let mut here = false;
    let mut out = Vec::with_capacity(ts.len());
    for (i, t) in ts.iter().enumerate() {
        out.push(here);
        match t {
            T::LParen => open.push(here),
            T::RParen => here = open.pop().unwrap_or(false),
            t => match t.kw() {
                Some("FROM")
                    if i > 1
                        && ts[i - 1].is_kw("DISTINCT")
                        && (ts[i - 2].is_kw("IS") || ts[i - 2].is_kw("NOT")) => {}
                Some("FROM" | "JOIN" | "TABLE" | "USING") => here = true,
                Some("SELECT" | "WHERE" | "ON" | "HAVING" | "BY" | "VALUES") => here = false,
                _ => {}
            },
        }
    }
    out
}

/// Whether the condition of a `WHERE` can hold for every row by its form (backlog S-25): a side of
/// an `OR` that names no known column (`true`, `1 = 1`, `$1`, `cast(true as boolean)`), or that
/// compares one column with itself and nothing else (`id = id`, `id is not distinct from id`).
/// A name that no table has (also a column that the server does not know yet) is no column, so
/// such a statement asks a person. Not a proof: `id > 0` and `id = 1 or id <> 1` count as conditions.
///
/// Only a column of the changed table counts. A bare name is one when the statement reads no other
/// table (`USING`, `FROM`). In a subquery only `t.x` counts, where `t` is the name of the target and
/// the subquery does not use it for something else: every other name there can be an alias
/// (`where (select true x)`) or a column of another table.
fn takes_every_row(ts: &[T], target: &Target, is_column: &dyn Fn(&T) -> bool) -> bool {
    fn parts<'a>(ts: &'a [T], by: &str) -> Vec<&'a [T]> {
        let depth = depths(ts);
        let mut out = Vec::new();
        let mut start = 0;
        for i in 0..ts.len() {
            if depth[i] == 0 && ts[i].is_kw(by) {
                out.push(&ts[start..i]);
                start = i + 1;
            }
        }
        out.push(&ts[start..]);
        out
    }
    // At a `(`: also `((select ...))`.
    let starts_query = |ts: &[T], i: usize| {
        let first = ts[i.min(ts.len())..].iter().find(|t| **t != T::LParen);
        first.is_some_and(|t| {
            ["SELECT", "TABLE", "VALUES", "WITH"]
                .iter()
                .any(|k| t.is_kw(k))
        })
    };
    let text = |t: &T| match t {
        T::Word(_, text) | T::Quoted(text) => text.to_lowercase(),
        _ => String::new(),
    };
    let mut ts = ts;
    // The parentheses of a subquery stay: they say that it is one.
    while ts.first() == Some(&T::LParen)
        && ts.len() > 2
        && skip_group(ts, 0) == ts.len()
        && !starts_query(ts, 1)
    {
        ts = &ts[1..ts.len() - 1];
    }
    let mut in_subquery = vec![false; ts.len()];
    for i in 0..ts.len() {
        if ts[i] == T::LParen && starts_query(ts, i + 1) {
            in_subquery[i..skip_group(ts, i)].fill(true);
        }
    }
    // The names that can be a column of any table.
    let known: Vec<usize> = (0..ts.len())
        .filter(|&i| {
            let next = ts.get(i + 1);
            is_column(&ts[i])
                && !matches!(next, Some(T::LParen | T::Period | T::Lit))
                && !is_grammar(ts, i)
        })
        .collect();
    let qualifier = |i: usize| (i >= 2 && ts[i - 1] == T::Period).then(|| &ts[i - 2]);
    let is_target = |t: &T| target.name.is_some() && exact(t, target.fold) == target.name;
    // The target, used only as `t.x` in the subqueries.
    let relation = relation_places(ts);
    let correlated = (0..ts.len()).all(|i| {
        !in_subquery[i] || !is_target(&ts[i]) || (ts.get(i + 1) == Some(&T::Period) && !relation[i])
    });
    let of_target = |i: usize| match qualifier(i) {
        // `t.x`, not a field of a value: `(...).t.x`. `s.t.x` only where no other table can be `s`
        // (`other_table.column.field`).
        Some(q) => {
            let period = |n: usize| i >= n && ts[i - n] == T::Period;
            let schema = target.alone && !in_subquery[i] && i >= 4 && ts[i - 4].is_name();
            let field = period(3) && (!schema || period(5));
            is_target(q) && !field && (!in_subquery[i] || correlated)
        }
        None => target.alone && !in_subquery[i] && !is_phrase(ts, i),
    };
    if !known.iter().any(|&i| of_target(i)) {
        return true;
    }
    // One column, more than once, and no value next to it (`a.id = b.id` is a join). This looks at
    // every name, so that a subquery hides no comparison (`(values (id = t.id))`).
    let names: HashSet<String> = known.iter().map(|&i| text(&ts[i])).collect();
    let tables: HashSet<String> = known
        .iter()
        .filter_map(|&i| qualifier(i))
        .map(text)
        .collect();
    let value = ts.iter().any(|t| *t == T::Lit || t.is_kw("SELECT"));
    if known.len() > 1 && names.len() == 1 && tables.len() < 2 && !value {
        return true;
    }
    let or = parts(ts, "OR");
    if or.len() > 1 {
        return or
            .into_iter()
            .any(|p| takes_every_row(p, target, is_column));
    }
    // `BETWEEN 1 AND 5`: its first part names the column.
    let and = parts(ts, "AND");
    and.len() > 1
        && and
            .into_iter()
            .all(|p| takes_every_row(p, target, is_column))
}

/// Whether a statement changes rows (see [`Footprint::writes`]): a DML keyword that is not part
/// of `FOR UPDATE`, `FOR NO KEY UPDATE`, `ON DELETE` / `ON UPDATE` of a key or a trigger.
fn writes(ts: &[T]) -> bool {
    ts.iter().enumerate().any(|(i, t)| {
        let prev = i.checked_sub(1).map(|p| &ts[p]);
        (t.is_kw("INSERT")
            || t.is_kw("UPDATE")
            || t.is_kw("DELETE")
            || t.is_kw("MERGE")
            || t.is_kw("TRUNCATE"))
            && !prev
                .is_some_and(|p| p.is_kw("FOR") || p.is_kw("KEY") || p.is_kw("ON") || p.is_kw("OR"))
    })
}

/// The table of `INSERT INTO t` without a column list (`VALUES`, `SELECT`, `DEFAULT VALUES`,
/// `WITH`), or of `MERGE INTO t ... INSERT VALUES`.
fn insert_all(ts: &[T], fold: bool) -> Option<Name> {
    for (i, t) in ts.iter().enumerate() {
        if t.is_kw("INSERT") && ts.get(i + 1).is_some_and(|t| t.is_kw("INTO")) {
            // `INSERT INTO t [AS a] (cols)`: the table may be qualified (refused before).
            let table = ts.get(i + 2)?.name(fold)?;
            let mut j = i + 3;
            if ts.get(j).is_some_and(|t| t.is_kw("AS")) {
                j += 2;
            } else if ts.get(j).is_some_and(|t| alias_name(t, fold).is_some())
                && !ts
                    .get(j)
                    .is_some_and(|t| t.is_kw("VALUES") || t.is_kw("SELECT"))
            {
                j += 1;
            }
            let column_list = matches!(ts.get(j), Some(T::LParen))
                && !ts
                    .get(j + 1)
                    .is_some_and(|t| t.is_kw("SELECT") || t.is_kw("WITH") || t.is_kw("VALUES"));
            if !column_list {
                return Some(table);
            }
        }
        if t.is_kw("MERGE") && ts.get(i + 1).is_some_and(|t| t.is_kw("INTO")) {
            let table = ts.get(i + 2)?.name(fold)?;
            let bare_insert = ts.windows(2).any(|w| {
                w[0].is_kw("INSERT")
                    && (w[1].is_kw("VALUES") || w[1].is_kw("DEFAULT") || w[1].is_kw("SELECT"))
            });
            if bare_insert {
                return Some(table);
            }
        }
    }
    None
}

// ------------------------------------------------------------------------------- markers

/// Which lens a caller reads through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lens {
    /// `owner`, `secret_read`: the tables, no masking.
    Base,
    /// `read`, `write`: `secret` columns masked.
    NoSecret,
    /// `masked_read`, `masked_write`: `personal` columns as pseudonyms, `secret` masked.
    Masked,
    /// Public-schema reads (card V-1b, design 9.9): both `personal` and `secret` columns are
    /// always the hidden-value marker (never plain text and never pseudonyms).
    Public,
}

/// Whether `s` has the shape of a pseudonym of the platform (`p_` and 12 hex characters).
pub fn is_pseudonym(s: &str) -> bool {
    s.len() == 2 + crate::privacy::PSEUDONYM_HEX_LEN
        && s.starts_with("p_")
        && s[2..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Whether a value holds the text of a pseudonym anywhere: alone, inside a longer text, or in an
/// array or a JSON value.
fn holds_pseudonym(v: &serde_json::Value) -> bool {
    const LEN: usize = 2 + crate::privacy::PSEUDONYM_HEX_LEN;
    match v {
        serde_json::Value::String(s) => s
            .as_bytes()
            .windows(LEN)
            .any(|w| std::str::from_utf8(w).is_ok_and(is_pseudonym)),
        serde_json::Value::Array(a) => a.iter().any(holds_pseudonym),
        serde_json::Value::Object(o) => o.values().any(holds_pseudonym),
        _ => false,
    }
}

/// One result column for [`mark_result`]: its class and whether the engine named a source
/// column in the database's own schema (a column that the lens covers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColumnFacts {
    pub class: DataClass,
    pub has_source: bool,
}

/// What [`mark_result`] decided for one column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Marked {
    pub class: DataClass,
    /// `None`, `Some(true)` hidden, `Some(false)` pseudonym.
    pub masking: Option<bool>,
}

/// Turns the cells of a result into markers for a caller of `lens` (module docs). Returns the
/// class and the masking of each column.
pub fn mark_result(
    lens: Lens,
    columns: &[ColumnFacts],
    rows: &mut [Vec<serde_json::Value>],
) -> Vec<Marked> {
    use serde_json::Value as J;
    let hidden = |class: DataClass| {
        serde_json::to_value(match class {
            DataClass::Secret => crate::privacy::HiddenValue::SECRET,
            _ => crate::privacy::HiddenValue::PERSONAL,
        })
        .expect("a marker serializes")
    };
    let pseudonym = |id: &str| serde_json::json!({ "$ruum": "pseudonym", "id": id });
    let mut out = Vec::with_capacity(columns.len());
    for (i, c) in columns.iter().enumerate() {
        let mut class = c.class;
        let cells = || rows.iter().filter_map(|r| r.get(i));
        let constant_seen = cells().any(|v| v.as_str() == Some(SECRET_CONSTANT));
        // The lens masked a column like secret that the platform labels less strictly (a tenant
        // view over a secret column): take the lens's word.
        if lens != Lens::Base && c.has_source && constant_seen {
            class = match (lens, class) {
                (_, DataClass::Normal) | (Lens::NoSecret, _) => DataClass::Secret,
                (_, other) => other,
            };
        }
        let masking = match (lens, class) {
            // The public never gets a pseudonym, whatever the class says (card PRIV-1, finding
            // PV-10): `ClassMap::restrict_views` finds the columns; this is the second lock.
            (Lens::Public, DataClass::Normal) => {
                let m = hidden(DataClass::Personal);
                let mut any = false;
                for cell in rows.iter_mut().filter_map(|r| r.get_mut(i)) {
                    if holds_pseudonym(cell) {
                        *cell = m.clone();
                        any = true;
                    }
                }
                any.then_some(true)
            }
            (Lens::Base, _) | (_, DataClass::Normal) => None,
            (Lens::NoSecret, DataClass::Personal) => None,
            (_, DataClass::Secret) => {
                let m = hidden(DataClass::Secret);
                for r in rows.iter_mut() {
                    if let Some(cell) = r.get_mut(i)
                        && !cell.is_null()
                    {
                        *cell = m.clone();
                    }
                }
                Some(true)
            }
            (Lens::Public, DataClass::Personal) => {
                // Card V-1b: personal columns are ALWAYS the hidden-value marker for public
                // reads (never plain text and never pseudonyms, so outsiders cannot link
                // records). NULL stays NULL.
                let m = hidden(DataClass::Personal);
                for r in rows.iter_mut() {
                    if let Some(cell) = r.get_mut(i)
                        && !cell.is_null()
                    {
                        *cell = m.clone();
                    }
                }
                Some(true)
            }
            (Lens::Masked, DataClass::Personal) => {
                let m = hidden(DataClass::Personal);
                let mut all_hidden = true;
                let mut any = false;
                let mut stale = false;
                for r in rows.iter_mut() {
                    let Some(cell) = r.get_mut(i) else { continue };
                    let next = match &*cell {
                        J::String(s) if s == SECRET_CONSTANT => Some(m.clone()),
                        J::String(s) if is_pseudonym(s) => {
                            all_hidden = false;
                            Some(pseudonym(s))
                        }
                        J::Null => None,
                        // A plain column of a table or view: through a current lens it holds a
                        // pseudonym, the constant or `NULL`. Anything else means the lens is
                        // behind the classes (review-Q-2-1 F-6): fail closed.
                        _ if c.has_source => {
                            stale = true;
                            Some(m.clone())
                        }
                        // An expression over pseudonyms (`length(email)`).
                        _ => {
                            all_hidden = false;
                            None
                        }
                    };
                    if !cell.is_null() {
                        any = true;
                    }
                    if let Some(n) = next {
                        *cell = n;
                    }
                }
                if stale {
                    tracing::warn!(
                        column = i,
                        "a personal column read through the masked lens held a value that is no \
                         pseudonym: the lens is behind the classes; the value is hidden"
                    );
                }
                Some(any && all_hidden)
            }
        };
        out.push(Marked { class, masking });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn map() -> ClassMap {
        let mut m = ClassMap::default();
        for (t, c, k) in [
            ("people", "id", DataClass::Normal),
            ("people", "email", DataClass::Personal),
            ("people", "name", DataClass::Personal),
            ("people", "token", DataClass::Secret),
            ("people", "score", DataClass::Normal),
            ("orders", "id", DataClass::Normal),
            ("orders", "person_email", DataClass::Personal),
            ("orders", "label", DataClass::Normal),
            ("orders", "amount", DataClass::Normal),
        ] {
            m.add(t, c, k);
        }
        m
    }

    fn classes(sql: &str, n: usize) -> Vec<DataClass> {
        let m = map();
        Footprint::of(EngineKind::Postgres, sql, &m).column_classes(n, &m)
    }

    use DataClass::{Normal as N, Personal as P, Secret as S};

    #[test]
    fn expressions_take_the_strictest_class_they_read() {
        assert_eq!(
            classes(
                "select lower(email), email || '', coalesce(name, 'x'), upper(token), score + 1, \
                 'constant' from people where id = 1",
                6
            ),
            vec![P, P, P, S, N, N]
        );
        assert_eq!(classes("select 'guess', $1", 2), vec![N, N]);
        assert_eq!(classes("select count(*) from people", 1), vec![N]);
        assert_eq!(classes("select count(token) from people", 1), vec![S]);
        assert_eq!(classes("select current_user", 1), vec![N]);
        assert_eq!(
            classes(
                "select p.email, o.label from orders o join people p on p.email = o.person_email",
                2
            ),
            vec![P, N]
        );
        assert_eq!(classes("select length(pin) from people", 1), vec![P]);
        // An alias of the select list and of a table is no column.
        assert_eq!(
            classes("select score s, id as k from people p order by s", 2),
            vec![N, N]
        );
        // A subquery in the select list.
        assert_eq!(
            classes("select (select max(token) from people) as t", 1),
            vec![S]
        );
        // A cast: the type is no column.
        assert_eq!(classes("select score::text from people", 1), vec![N]);
    }

    #[test]
    fn the_server_falls_back_to_the_whole_statement_when_it_cannot_tell() {
        // A set operation: every column the statement names, at least personal.
        assert_eq!(
            classes("select id from people union select id from orders", 1),
            vec![P]
        );
        assert_eq!(
            classes(
                "select score from people union select length(token) from people",
                1
            ),
            vec![S]
        );
        // A CTE whose column has another name: the name is unknown, the statement names token.
        assert_eq!(
            classes(
                "with x as (select token as t from people) select upper(t) from x",
                1
            ),
            vec![P]
        );
        let m = map();
        let f = Footprint::of(
            EngineKind::Postgres,
            "with x as (select token as t from people) select upper(t) from x",
            &m,
        );
        assert_eq!(f.statement_class(&m), S);
        // One wildcard with expressions: aligned.
        assert_eq!(
            classes("select *, upper(token) from orders, people", 14)[13],
            S
        );
        // Two wildcards: the whole statement.
        assert_eq!(
            classes("select p.*, o.* from people p, orders o", 9),
            vec![S; 9]
        );
        // EXPLAIN: the plan is text.
        assert_eq!(classes("explain select * from people", 1), vec![N]);
    }

    #[test]
    fn writes_read_and_write_every_column_they_name() {
        let m = map();
        let w = |sql: &str| Footprint::of(EngineKind::Postgres, sql, &m).write_class(&m);
        assert_eq!(w("update people set score = score + 1 where id = 1"), N);
        assert_eq!(w("update people set nick = email where id = 1"), P);
        assert_eq!(
            w("update people set score = 1 where id = 1 returning email"),
            P
        );
        assert_eq!(w("update people set score = 1 where token is null"), S);
        assert_eq!(
            w(
                "insert into orders (id, person_email, label) select id + 100, 'x', email from people"
            ),
            P
        );
        assert_eq!(
            w("insert into orders (id, label, amount) values (1, 'a', 2)"),
            N
        );
        // Without a column list every column is written.
        assert_eq!(w("insert into orders values (1, 'x', 'y', 2)"), P);
        assert_eq!(w("insert into orders default values"), P);
        assert_eq!(w("insert into people select * from people"), S);
        assert_eq!(w("delete from orders o where o.id = 3"), N);
        assert_eq!(w("delete from people where email = 'x'"), P);
        assert_eq!(
            w(
                "with x as (select id from people) update orders set amount = 1 where id in (select id from x)"
            ),
            N
        );
        // A name the server cannot resolve counts as personal.
        assert_eq!(w("update orders set label = mystery where id = 1"), P);
        // Review-Q-2-2 P-3: a whole row (`p::text`, `row_to_json(p)`, `returning p`) reads every
        // column of its table; functional notation (`email(p)`) reads that column; an alias
        // with a column list renames columns, so each counts as the strictest of its table.
        assert_eq!(
            w(
                "update orders set label = (select p::text from people p where p.id = 1) where id = 1"
            ),
            S
        );
        assert_eq!(
            w(
                "update orders set label = email(p) from people p where p.id = orders.id and orders.id = 2"
            ),
            P
        );
        assert_eq!(
            w(
                "update orders set label = token(p) from people p where p.id = orders.id and orders.id = 3"
            ),
            S
        );
        assert_eq!(
            w(
                "update orders set label = row_to_json(p)::text from people p where p.id = orders.id"
            ),
            S
        );
        assert_eq!(
            w(
                "update orders set label = upper(score) from people p(id, score, x, y, z) where p.id = orders.id"
            ),
            S
        );
        assert_eq!(
            w("update people p set score = 1 where id = 1 returning p"),
            S
        );
        // Table positions stay tables.
        assert_eq!(
            w(
                "update orders o set amount = 1 from people p, orders q where o.id = p.id and q.id = o.id"
            ),
            N
        );
        assert_eq!(
            w("delete from orders o using people p where o.id = p.id"),
            N
        );
        assert_eq!(w("truncate orders"), N);
    }

    #[test]
    fn whole_rows_and_renamed_columns_label_strictly() {
        // Review-Q-2-2 P-4: never `normal` for a whole row or a renamed personal column.
        assert_eq!(
            classes("select row_to_json(p) from people p where id = 1", 1),
            vec![S]
        );
        assert_eq!(classes("select p::text, p.id from people p", 2), vec![S, N]);
        assert_eq!(
            classes(
                "select upper(score) from people p(id, score, x, y, z, w) where id = 1",
                1
            ),
            vec![S]
        );
        assert_eq!(
            classes("select email(p), score(p) from people p", 2),
            vec![P, N]
        );
        assert_eq!(classes("select to_json(o) from orders o", 1), vec![P]);
        // A table in a FROM list and an alias definition are no whole row.
        assert_eq!(
            classes(
                "select o.label, p.score from orders o, people p where o.id = p.id",
                2
            ),
            vec![N, N]
        );
        let m = map();
        let f = Footprint::of(
            EngineKind::Postgres,
            "select count(*) from orders o, people p where o.id = p.id",
            &m,
        );
        assert_eq!(f.column_classes(1, &m), vec![N]);
    }

    #[test]
    fn matched_deletions_need_a_target_condition() {
        let classes = map();
        let needs_approval = |join, clause| {
            let sql = format!(
                "merge into orders o using people p on {join} when matched {clause} then delete"
            );
            Footprint::of(EngineKind::Postgres, &sql, &classes).destructive()
        };
        assert!(needs_approval("true", ""));
        assert!(needs_approval("1 = 1", "and p.id > 0"));
        assert!(!needs_approval("o.id = p.id", ""));
        assert!(!needs_approval("true", "and o.id = 1"));
        assert!(needs_approval("o.id = p.id or true", ""));
        // Rows that the join does not find need a condition of their own; each clause counts; the
        // place of the statement does not matter.
        for (sql, want) in [
            ("when not matched by source then delete", true),
            ("when not matched by source and o.id = 1 then delete", false),
            ("when matched then update set id = 2", false),
            ("when not matched by source then update set id = 2", true),
            (
                "when not matched by source and o.id = 1 then update set id = 2",
                false,
            ),
            ("when not matched then insert (id) values (1)", false),
            (
                "when matched and o.id = 1 then delete when not matched by source then delete",
                true,
            ),
        ] {
            let merge = format!("merge into orders o using people p on o.id = p.id {sql}");
            for sql in [merge.clone(), format!("explain analyze {merge}")] {
                let f = Footprint::of(EngineKind::Postgres, &sql, &classes);
                assert_eq!(f.destructive(), want, "{sql}");
            }
        }
        let inside = "with gone as (merge into orders o using people p on true when matched then \
                      delete returning 1) select count(*) from gone";
        assert!(Footprint::of(EngineKind::Postgres, inside, &classes).destructive());
    }

    /// A `MERGE` that updates follows the rule of an `UPDATE`, and says so with the same reason.
    #[test]
    fn matched_updates_need_a_target_condition() {
        use crate::databases::access::approvals::ApprovalReason::{
            DeleteWithoutWhere, UpdateWithoutWhere,
        };
        let classes = map();
        let reasons = |sql: &str| {
            Footprint::of(EngineKind::Postgres, sql, &classes)
                .destructive_reasons
                .clone()
        };
        let merge = "merge into orders o using people p on";
        let change = "then update set amount = 0";
        for (rest, want) in [
            (
                format!("true when matched {change}"),
                vec![UpdateWithoutWhere],
            ),
            (
                format!("1 = 1 when matched and p.id > 0 {change}"),
                vec![UpdateWithoutWhere],
            ),
            (
                format!("o.id = p.id or true when matched {change}"),
                vec![UpdateWithoutWhere],
            ),
            (format!("o.id = p.id when matched {change}"), vec![]),
            (format!("true when matched and o.id = 1 {change}"), vec![]),
            (
                format!("o.id = p.id when not matched by source {change}"),
                vec![UpdateWithoutWhere],
            ),
            (
                format!("true when matched and o.id = 1 then delete when matched {change}"),
                vec![UpdateWithoutWhere],
            ),
            (
                format!("true when matched and p.id = 1 then delete when matched {change}"),
                vec![DeleteWithoutWhere, UpdateWithoutWhere],
            ),
            ("true when matched then do nothing".to_string(), vec![]),
        ] {
            let sql = format!("{merge} {rest}");
            for sql in [
                sql.clone(),
                format!("explain analyze {sql}"),
                format!("with done as ({sql} returning 1) select count(*) from done"),
            ] {
                assert_eq!(reasons(&sql), want, "{sql}");
            }
        }
    }

    #[test]
    fn destructive_statements_are_found() {
        let m = map();
        let d = |sql: &str| Footprint::of(EngineKind::Postgres, sql, &m).destructive();
        assert!(d("delete from orders"));
        assert!(d("update orders set amount = 0"));
        assert!(d("truncate orders"));
        assert!(d(
            "with x as (delete from orders returning id) select count(*) from x"
        ));
        assert!(d(
            "update orders set amount = (select max(score) from people where id = 1)"
        ));
        for all in [
            "true",
            "1 = 1",
            "(true)",
            "not false",
            "$1",
            "now() is not null",
            "exists (select 1)",
            "id = 1 or true",
            "(id = 1 or (1 = 1 and true))",
            "id = id",
            "orders.id = orders.id",
            "true returning id",
            "cast(true as boolean)",
            "true::boolean",
            "id is not distinct from id",
            "id::integer = orders.id",
            "id is null or id is not null",
            "no_such_column = 1",
            "true;",
            "(values (id is not distinct from orders.id))",
            "exists (table people)",
        ] {
            assert!(d(&format!("delete from orders where {all}")), "{all}");
            assert!(
                d(&format!("update orders set amount = 0 where {all}")),
                "{all}"
            );
        }
        for some in [
            "id between 1 and 5",
            "id = 1 and true",
            "id = $1",
            "(id = 1)",
            "id = 1 or amount = 2",
            "\"id\" = 1",
            "lower(label) = 'a'",
            "id is null",
            "id in (select id from people)",
            "orders.id = people.id",
            "exists (select 1 from people where people.id = orders.id)",
        ] {
            assert!(!d(&format!("delete from orders where {some}")), "{some}");
        }
        // A column with the name of a word or a type does not make these a condition.
        let mut odd = map();
        for c in [
            "true",
            "boolean",
            "precision",
            "year",
            "zone",
            "C",
            "between",
            "system_user",
            "timestamp",
            "time",
            "object",
            "days",
            "odd",
            "both",
            "asymmetric",
            "glob",
            "value",
            "key",
            "document",
            "content",
        ] {
            odd.add("odd", c, DataClass::Normal);
        }
        for all in [
            "true",
            "true::boolean",
            "cast(true as boolean)",
            "1::double precision = 1",
            "boolean 'true'",
            "extract(year from now()) > 0",
            "now() at time zone 'utc' is not null",
            "'a' collate \"C\" = 'a'",
            "2 between 1 and 3",
            "system_user is not null",
            "(select true year)",
            "((select true year))",
            "exists (select 1 from (select 1) year)",
            "exists (select year from odd)",
            "exists (select odd.year from (select 1 year) odd)",
            "exists (table odd)",
            "timestamp with time zone '2020-01-01' is not null",
            "interval '1' year is not null",
            "cast('1' as interval year) is not null",
            "year is not distinct from make_interval(year => null)",
            "'{}' is json object",
            "make_interval(days => 1) is not null",
            "trim(both from ' a ') = 'a'",
            "1 in odd",
            "2 between asymmetric (1) and (3)",
            "2 between asymmetric -1 and 3",
            "('a') glob cast('a' as text)",
            "null glob cast('a' as text) is null",
            "json_object(('a') value -1) is not null",
            "json_object((array['a'])[1] value -1) is not null",
            "xmlparse(document cast('<x/>' as text)) is not null",
            "xmlparse(content cast('<x/>' as text)) is not null",
        ] {
            let f = Footprint::of(
                EngineKind::Postgres,
                &format!("delete from odd where {all}"),
                &odd,
            );
            assert!(f.destructive(), "{all}");
        }
        for some in [
            "\"true\"",
            "year = 2020",
            "id::text = 'a'",
            "boolean",
            "year in (select year from odd)",
            "exists (select 1 from people p where p.id = odd.year)",
            "exists (select 1 from people p where p.id = odd.year limit 1)",
            "year is distinct from 1",
            "\"C\" similar to 'a'",
            "days at time zone 'utc' is null",
            "key = 'a'",
            "content is null",
            "lower(content) = 'a'",
            "lower(value) = 'a'",
            "not days is null",
        ] {
            let f = Footprint::of(
                EngineKind::Postgres,
                &format!("delete from odd where {some}"),
                &odd,
            );
            assert!(!f.destructive(), "{some}");
        }
        for sql in [
            "delete from only orders as o where exists (select 1 from people where id = o.id)",
            "update orders o set amount = 0 where exists (select 1 from people p where p.id = o.id)",
        ] {
            assert!(!d(sql), "{sql}");
        }
        // Another table of the statement: only a column of the changed table is a condition.
        for sql in [
            "delete from orders using people where people.id = 1",
            "delete from orders using people where score = 1",
            "delete from orders using people where people.orders.id is not null",
            "delete from orders where exists (select 1 from people where people.orders.id = 1)",
            "delete from orders where ('((1,2))'::orders).orders.id is not null",
            "delete from orders where ('(((1)),0)'::orders).label.orders.id is not null",
            "update orders set amount = 0 where (array['((1,2))'::orders])[1].orders.id is not null",
            "delete from orders using people where orders.id = people.id or people.id = 1",
            "update orders o set amount = 0 from people p where p.id = 1",
            "delete from orders using \"Orders\" where \"Orders\".id = 1",
            "delete from public.orders using other.orders where other.orders.id = 1",
        ] {
            assert!(d(sql), "{sql}");
        }
        // The changed table has the name of a schema.
        let mut schema = map();
        schema.add("information_schema", "tables", DataClass::Normal);
        for (rest, all) in [
            ("from information_schema.tables", true),
            ("from people, information_schema.tables", true),
            ("from (people cross join information_schema.tables)", true),
            ("union select distinct from information_schema.tables", true),
            ("from people where id = information_schema.tables", false),
            (
                "from people where id is not distinct from information_schema.tables",
                false,
            ),
        ] {
            for head in [
                "delete from information_schema",
                "update information_schema set tables = 0",
            ] {
                let sql = format!("{head} where exists (select 1 {rest})");
                let f = Footprint::of(EngineKind::Postgres, &sql, &schema);
                assert_eq!(f.destructive(), all, "{sql}");
            }
        }
        // The work grows with the length of the text, not with its square.
        let many = |one: &str| vec![one; 8_000].join(" or ");
        assert!(!d(&format!("delete from orders where {}", many("id = 1"))));
        let inner = many("p.id = orders.id");
        assert!(!d(&format!(
            "delete from orders where exists (select 1 from people p where {inner})"
        )));
        let lite = |sql: &str| Footprint::of(EngineKind::Sqlite, sql, &m).destructive();
        assert!(lite(
            "update or fail orders set amount = 0 from people as fail where fail.id = 1"
        ));
        assert!(!lite(
            "update or fail orders set amount = 0 from people as p where p.id = Orders.id"
        ));
        assert!(!lite("update or fail orders set amount = 0 where id = 1"));
        for sql in [
            "delete from orders using people where orders.id = people.id and people.id = 1",
            "delete from public.orders using people where orders.id = 1",
            "delete from public.orders where public.orders.id = 1",
            "update orders o set amount = 0 from people p where p.id = o.id",
        ] {
            assert!(!d(sql), "{sql}");
        }
        assert!(!d("delete from orders where id = 1"));
        assert!(!d("update orders set amount = 0 where id = 1"));
        assert!(!d(
            "insert into orders (id) values (1) on conflict (id) do update set amount = 1"
        ));
        assert!(!d("select * from orders for update"));
        assert!(!d("select 1"));
        let w = |sql: &str| Footprint::of(EngineKind::Postgres, sql, &m).writes();
        assert!(w(
            "with x as (select 1) update orders set amount = 1 where id = 1"
        ));
        assert!(w(
            "with d as (delete from orders where id = 1 returning id) select * from d"
        ));
        assert!(w("insert into orders (id) values (1)"));
        assert!(!w("select * from orders for update"));
        assert!(!w("select * from orders for no key update"));
        assert!(!w("select 1"));
    }

    #[test]
    fn class_keys_parse_with_quotes() {
        assert_eq!(
            parse_class_key("public.people.email"),
            Some(("public".into(), "people".into(), "email".into()))
        );
        assert_eq!(
            parse_class_key(r#"public."we.ird"."a""b""#),
            Some(("public".into(), "we.ird".into(), "a\"b".into()))
        );
        assert_eq!(parse_class_key("public.people"), None);
        assert_eq!(parse_class_key("a.b.c.d"), None);
        for key in ["public.t.c", r#"public."x.y".z"#, r#""p""q".t."c.d""#] {
            let (s, t, c) = parse_class_key(key).unwrap();
            assert_eq!(super::super::class_key(&s, &t, &c), key);
        }
    }

    #[test]
    fn the_class_map_takes_the_stricter_of_store_and_manifest() {
        let store = vec![
            ("public".to_string(), "t".to_string(), "a".to_string(), N),
            ("public".to_string(), "t".to_string(), "b".to_string(), N),
            ("public".to_string(), "t".to_string(), "c".to_string(), S),
        ];
        let manifest = HashMap::from([
            ("public.t.a".to_string(), N),
            ("public.t.c".to_string(), N),
            ("public.t.d".to_string(), S),
            ("public.t.e".to_string(), N),
        ]);
        let m = class_map(EngineKind::Postgres, &store, &manifest);
        // b is not in the manifest (a person took it back): personal.
        assert_eq!(m.class("t", "a"), Some(N));
        assert_eq!(m.class("t", "b"), Some(P));
        assert_eq!(m.class("t", "c"), Some(S));
        assert_eq!(m.class("t", "d"), Some(S));
        assert_eq!(m.class("t", "e"), Some(P));
    }

    #[test]
    fn markers_follow_the_lens() {
        let cols = [
            ColumnFacts {
                class: N,
                has_source: true,
            },
            ColumnFacts {
                class: P,
                has_source: true,
            },
            ColumnFacts {
                class: S,
                has_source: true,
            },
            ColumnFacts {
                class: P,
                has_source: true,
            },
            ColumnFacts {
                class: P,
                has_source: false,
            },
            ColumnFacts {
                class: N,
                has_source: true,
            },
            ColumnFacts {
                class: N,
                has_source: false,
            },
        ];
        let row = || {
            vec![
                json!(1),
                json!("p_0123456789ab"),
                json!(SECRET_CONSTANT),
                json!(SECRET_CONSTANT),
                json!(14),
                json!(SECRET_CONSTANT),
                json!(SECRET_CONSTANT),
            ]
        };
        let mut rows = vec![
            row(),
            vec![
                json!(2),
                json!(null),
                json!(null),
                json!(null),
                json!(null),
                json!(null),
                json!("x"),
            ],
        ];
        let m = mark_result(Lens::Masked, &cols, &mut rows);
        assert_eq!(rows[0][0], json!(1));
        assert_eq!(
            rows[0][1],
            json!({ "$ruum": "pseudonym", "id": "p_0123456789ab" })
        );
        assert_eq!(rows[0][2], json!({ "$ruum": "hidden", "class": "secret" }));
        assert_eq!(
            rows[0][3],
            json!({ "$ruum": "hidden", "class": "personal" })
        );
        assert_eq!(rows[0][4], json!(14));
        // A view column that the lens masked like secret.
        assert_eq!(rows[0][5], json!({ "$ruum": "hidden", "class": "secret" }));
        // A constant of the statement itself is never masked.
        assert_eq!(rows[0][6], json!(SECRET_CONSTANT));
        assert_eq!(rows[1][1], json!(null));
        assert_eq!(
            m[1],
            Marked {
                class: P,
                masking: Some(false)
            }
        );
        assert_eq!(
            m[2],
            Marked {
                class: S,
                masking: Some(true)
            }
        );
        assert_eq!(
            m[3],
            Marked {
                class: P,
                masking: Some(true)
            }
        );
        assert_eq!(
            m[5],
            Marked {
                class: S,
                masking: Some(true)
            }
        );
        assert_eq!(
            m[6],
            Marked {
                class: N,
                masking: None
            }
        );

        // nosecret: personal values are shown, secrets hidden.
        let mut rows = vec![vec![json!("a@b"), json!("RUUM:HIDDEN")]];
        let m = mark_result(
            Lens::NoSecret,
            &[
                ColumnFacts {
                    class: P,
                    has_source: true,
                },
                ColumnFacts {
                    class: S,
                    has_source: false,
                },
            ],
            &mut rows,
        );
        assert_eq!(rows[0][0], json!("a@b"));
        assert_eq!(rows[0][1], json!({ "$ruum": "hidden", "class": "secret" }));
        assert_eq!(m[0].masking, None);
        // Review-Q-2-1 F-6: a raw value in a personal source column (a lens behind the classes)
        // is hidden, never labelled a pseudonym; an expression keeps its value.
        let mut rows = vec![
            vec![json!(10), json!(10)],
            vec![json!("p_0123456789ab"), json!(11)],
        ];
        let m = mark_result(
            Lens::Masked,
            &[
                ColumnFacts {
                    class: P,
                    has_source: true,
                },
                ColumnFacts {
                    class: P,
                    has_source: false,
                },
            ],
            &mut rows,
        );
        assert_eq!(
            rows[0][0],
            json!({ "$ruum": "hidden", "class": "personal" })
        );
        assert_eq!(
            rows[1][0],
            json!({ "$ruum": "pseudonym", "id": "p_0123456789ab" })
        );
        assert_eq!(rows[0][1], json!(10));
        assert_eq!(m[0].class, P);
        let mut rows = vec![vec![json!("nick-1")]];
        let m = mark_result(
            Lens::Masked,
            &[ColumnFacts {
                class: P,
                has_source: true,
            }],
            &mut rows,
        );
        assert_eq!(
            rows[0][0],
            json!({ "$ruum": "hidden", "class": "personal" })
        );
        assert_eq!(m[0].masking, Some(true));
        // Base: nothing changes.
        let mut rows = vec![vec![json!("tok")]];
        mark_result(
            Lens::Base,
            &[ColumnFacts {
                class: S,
                has_source: true,
            }],
            &mut rows,
        );
        assert_eq!(rows[0][0], json!("tok"));
    }

    #[test]
    fn pseudonym_shapes() {
        assert!(is_pseudonym("p_0123456789ab"));
        assert!(!is_pseudonym("p_0123456789AB"));
        assert!(!is_pseudonym("p_0123456789a"));
        assert!(!is_pseudonym("x_0123456789ab"));
    }

    #[test]
    fn public_lens_hides_personal_and_secret_and_never_emits_pseudonyms() {
        let mut rows = vec![
            vec![
                json!(1),
                json!("p_0123456789ab"),
                json!("alice@example.com"),
                json!(SECRET_CONSTANT),
                json!(null),
            ],
            vec![
                json!(2),
                json!(null),
                json!("bob@example.com"),
                json!("raw-secret"),
                json!("plain"),
            ],
        ];
        let marked = mark_result(
            Lens::Public,
            &[
                ColumnFacts {
                    class: N,
                    has_source: true,
                },
                ColumnFacts {
                    class: P,
                    has_source: true,
                },
                ColumnFacts {
                    class: P,
                    has_source: false,
                },
                ColumnFacts {
                    class: S,
                    has_source: true,
                },
                ColumnFacts {
                    class: N,
                    has_source: true,
                },
            ],
            &mut rows,
        );
        assert_eq!(rows[0][0], json!(1));
        assert_eq!(
            rows[0][1],
            json!({ "$ruum": "hidden", "class": "personal" })
        );
        assert_eq!(
            rows[0][2],
            json!({ "$ruum": "hidden", "class": "personal" })
        );
        assert_eq!(rows[0][3], json!({ "$ruum": "hidden", "class": "secret" }));
        assert_eq!(rows[0][4], json!(null));
        assert_eq!(rows[1][1], json!(null));
        assert_eq!(
            rows[1][2],
            json!({ "$ruum": "hidden", "class": "personal" })
        );
        assert_eq!(rows[1][3], json!({ "$ruum": "hidden", "class": "secret" }));
        assert_eq!(rows[1][4], json!("plain"));
        assert_eq!(marked[0].masking, None);
        assert_eq!(marked[1].masking, Some(true));
        assert_eq!(marked[2].masking, Some(true));
        assert_eq!(marked[3].masking, Some(true));
        assert_eq!(marked[4].masking, None);
    }

    #[test]
    fn public_query_hidden_column_rules_allow_plain_select_and_block_oracles() {
        let m = map();
        let check = |sql: &str| {
            Footprint::of(EngineKind::Postgres, sql, &m).public_query_uses_hidden_column(
                EngineKind::Postgres,
                sql,
                &m,
            )
        };
        // Allowed: plain projections (including personal/secret, which Lens::Public hides),
        // filters and ordering on normal columns only, count(*).
        assert!(!check("select * from people"));
        assert!(!check(
            "select id, score, email, token from people where score > 5 order by id"
        ));
        assert!(!check("select id, score as s from people order by s"));
        assert!(!check(
            "select id, score from people order by 1 desc, 2 asc"
        ));
        assert!(!check("select count(*) from people where score >= 0"));
        assert!(!check(
            "select p.id, o.label from people p join orders o on p.id = o.id"
        ));
        // Refused: linking, filtering, ordering, grouping, distinct, expressions on hidden cols.
        assert!(check("select id from people where email = 'a@b.c'"));
        assert!(check(
            "select a.id, b.id from people a join people b on a.email = b.email"
        ));
        assert!(check("select distinct email from people"));
        assert!(check("select count(distinct email) from people"));
        assert!(check("select id from people group by email"));
        assert!(check("select id from people order by email"));
        assert!(check("select id, email as e from people order by e"));
        assert!(check("select id, email from people order by 2"));
        assert!(check("select id, lower(email) from people"));
        assert!(check(
            "select case when email = 'a' then null else 1 end from people"
        ));
        assert!(check("select id from people where token is not null"));
        // Kimi review of V-1b, finding 2: an alias with the name of a hidden column.
        assert!(check("select count(*) as email from people group by email"));
        assert!(check(
            "select id as email from people where email = 'a@b.c'"
        ));
        assert!(check("select score as email from people order by email"));
        // Kimi re-check of V-1b: a FROM inside a function, an alias reused in a subquery, a
        // hidden column in the select list of a second subquery.
        assert!(check(
            "select a.id, b.id from people a join people b on a.id < b.id \
             and trim(both ' ' from a.email) = trim(both ' ' from b.email)"
        ));
        assert!(check(
            "select a.id, b.id from (select a.id, b.id from orders a, orders b) x, \
             people a, people b where a.name = b.name"
        ));
        assert!(check(
            "select id from people where id in (select id from orders) \
             and 'x' in (select email from people)"
        ));
        assert!(!check(
            "select id, trim(both ' ' from label) from orders where id in (select id from orders)"
        ));
        // Kimi re-check 3 of V-1b: an alias with the name of a table.
        assert!(check(
            "select people.email || '' as leaked, (select 1 from orders as people) from people"
        ));
        assert!(check("select people.id from orders as people"));
        // Kimi re-check 5: grouping ordinals inside ROLLUP; any GROUP BY with a hidden column
        // projected.
        assert!(check(
            "select email, count(*) from people group by rollup(1)"
        ));
        assert!(check("select id, email from people group by id"));
        assert!(!check("select id, count(*) from people group by id"));
        // Quoted case variants are different tables for the table budget.
        let mut cases = ClassMap::default();
        for t in ["abc", "Abc", "ABC"] {
            cases.add(t, "id", DataClass::Normal);
        }
        let fp = Footprint::of(
            EngineKind::Postgres,
            r#"select 1 from "abc", "Abc", "ABC", abc, ABC"#,
            &cases,
        );
        assert_eq!(fp.distinct_tables(), 3);
        // Kimi re-check 7: a quoted upper-case table next to the real one; whole-row reads.
        let rows = "select a.id, b.id from people as a join people as b on a.id < b.id \
                    and to_json(a)->>'email' = to_json(b)->>'email'";
        // Fresh maps: each has its own hash order.
        for _ in 0..8 {
            let mut m3 = map();
            m3.add("PEOPLE", "id", DataClass::Normal);
            assert!(
                Footprint::of(EngineKind::Postgres, rows, &m3).public_query_uses_hidden_column(
                    EngineKind::Postgres,
                    rows,
                    &m3
                )
            );
        }
        // Kimi re-check 4: a quoted upper-case normal column next to a personal one.
        let mut m2 = map();
        m2.add("people", "EMAIL", DataClass::Normal);
        let grouped = "select people.email, array_agg(people.id) from people group by 1";
        assert!(
            Footprint::of(EngineKind::Postgres, grouped, &m2).public_query_uses_hidden_column(
                EngineKind::Postgres,
                grouped,
                &m2
            )
        );
        let sql =
            "select a.id, b.id from people a join people b on a.id < b.id and a.email = b.email";
        assert!(
            Footprint::of(EngineKind::Postgres, sql, &m2).public_query_uses_hidden_column(
                EngineKind::Postgres,
                sql,
                &m2
            )
        );
        assert!(check(
            "with x as (select id, email from people) select id from x"
        ));
        assert!(check(
            "select id from people where id in (select id from people where email = 'x')"
        ));
    }

    #[test]
    fn class_map_fingerprint_changes_when_class_tightens() {
        let mut m = map();
        let tables: BTreeSet<String> = ["people".to_string()].into_iter().collect();
        let f1 = m.fingerprint(&tables);
        m.add("people", "score", DataClass::Personal);
        let f2 = m.fingerprint(&tables);
        assert_ne!(f1, f2);
        // A table that is not listed counts too: a listed view can read it (card CORE-3).
        m.add("behind_a_view", "email", DataClass::Normal);
        let f3 = m.fingerprint(&tables);
        assert_ne!(f2, f3);
        m.add("behind_a_view", "email", DataClass::Personal);
        assert_ne!(f3, m.fingerprint(&tables));
    }
}

#[cfg(test)]
#[path = "postgres_mask_tests.rs"]
mod engine_tests;

#[cfg(test)]
#[path = "postgres_mask_view_tests.rs"]
mod view_tests;
