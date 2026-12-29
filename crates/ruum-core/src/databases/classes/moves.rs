//! Which column a name stands for after a schema change on SQLite (card A2W-2).
//!
//! SQLite has no column identity, and names alone hide a rename whose old name is used again in the
//! same change, or a swap of two names. So the platform follows the names through the text of the
//! change ([`NameMoves::of`]). A column that the text drops, or whose table it drops, has no
//! successor: what the change puts in its place counts as made again. A text that cannot be followed
//! counts as one that made every column again.
//!
//! The columns of a view are not in the text: SQLite names them after the query, which can change with
//! every rename, drop and new column of a table (`select *`). They count as made again by such a
//! change. Only when the change adds columns and drops or renames nothing, a view with the same names
//! as before is the same.

use super::{ColumnRow, LiveColumn};
use crate::databases::query::rules;
use ruum_dbengine::{ColumnRef, EngineKind};
use sqlparser::ast::{
    AlterTableOperation, Ident, ObjectName, ObjectType, RenameTableNameKind, Statement,
};
use std::collections::{BTreeSet, HashMap};

/// One step of a change. SQLite compares names without the case of ASCII letters: all are lower case.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    RenameTable(String, String),
    /// Table, old name, new name.
    RenameColumn(String, String, String),
    DropTable(String),
    DropColumn(String, String),
    /// It moves no name of a table, but it can move those of a view.
    AddColumn,
}

/// The renames, drops and new columns of a change that ran, in their order; `None` when the text does
/// not tell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameMoves(Option<Vec<Step>>);

impl NameMoves {
    /// The moves of the SQLite text `up`; `None` when it renames, drops and adds nothing.
    pub fn of(up: &str) -> Option<Self> {
        let words = rules::statement_words(EngineKind::Sqlite, up);
        // No words: the text could not be split.
        if !words.is_empty() && !["rename", "drop", "add"].iter().any(|w| words.contains(*w)) {
            return None;
        }
        let steps = rules::read_statements(EngineKind::Sqlite, up, |all| {
            let mut steps = Vec::new();
            for s in all {
                read(s, &mut steps)?;
            }
            Some(steps)
        });
        let steps = steps.flatten();
        (steps.as_ref().is_none_or(|s| !s.is_empty())).then_some(Self(steps))
    }

    /// Whether the text could be followed.
    pub(super) fn known(&self) -> bool {
        self.0.is_some()
    }

    /// For each column of `live`, the place in `existing` of the column that it was before.
    pub(super) fn origins(
        &self,
        existing: &[ColumnRow],
        live: &[LiveColumn],
    ) -> Vec<Option<usize>> {
        let Some(steps) = &self.0 else {
            return vec![None; live.len()];
        };
        let mut at: HashMap<(String, String), usize> = existing
            .iter()
            .enumerate()
            .filter(|(_, r)| r.is_live())
            .map(|(j, r)| ((lower(&r.column.table), lower(&r.column.column)), j))
            .collect();
        for step in steps {
            match step {
                Step::RenameTable(from, to) => {
                    at = at
                        .into_iter()
                        .map(|((t, c), j)| ((if t == *from { to.clone() } else { t }, c), j))
                        .collect();
                }
                Step::RenameColumn(table, from, to) => {
                    if let Some(j) = at.remove(&(table.clone(), from.clone())) {
                        at.insert((table.clone(), to.clone()), j);
                    }
                }
                Step::AddColumn => {}
                Step::DropTable(table) => at.retain(|(t, _), _| t != table),
                Step::DropColumn(table, column) => {
                    at.remove(&(table.clone(), column.clone()));
                }
            }
        }
        let only_adds = steps.iter().all(|s| *s == Step::AddColumn);
        let same_view = |l: &LiveColumn| {
            let of = |c: &&ColumnRef| c.schema == l.column.schema && c.table == l.column.table;
            let now: BTreeSet<&ColumnRef> = live.iter().map(|x| &x.column).filter(of).collect();
            let before = existing.iter().filter(|r| r.is_live()).map(|r| &r.column);
            now == before.filter(of).collect::<BTreeSet<_>>()
        };
        live.iter()
            .map(|l| {
                if l.view && !(only_adds && same_view(l)) {
                    return None;
                }
                at.get(&(lower(&l.column.table), lower(&l.column.column)))
                    .copied()
            })
            .collect()
    }
}

fn lower(name: &str) -> String {
    name.to_ascii_lowercase()
}

fn column(i: &Ident) -> String {
    lower(&i.value)
}

/// A table of the schema `main`; `None` for one of another schema.
fn table(name: &ObjectName) -> Option<String> {
    let part = |i: usize| name.0.get(i)?.as_ident().map(column);
    match name.0.len() {
        1 => part(0),
        2 if part(0)? == "main" => part(1),
        _ => None,
    }
}

/// Adds the steps of `s`; `None` for a statement that can move names in a way not known here. A
/// temporary table hides the table of its name, so the names after it are not known either.
fn read(s: &Statement, steps: &mut Vec<Step>) -> Option<()> {
    match s {
        Statement::CreateTable(c) if !c.temporary => {}
        Statement::CreateView(c) if !c.temporary => {}
        Statement::CreateIndex(_)
        | Statement::CreateTrigger(_)
        | Statement::DropTrigger(_)
        | Statement::Query(_)
        | Statement::Insert(_)
        | Statement::Update(_)
        | Statement::Delete(_) => {}
        Statement::Drop {
            object_type: ObjectType::Index,
            ..
        } => {}
        Statement::Drop {
            object_type: ObjectType::Table | ObjectType::View,
            names,
            ..
        } => {
            for n in names {
                steps.push(Step::DropTable(table(n)?));
            }
        }
        Statement::AlterTable(a) => {
            let mut name = table(&a.name)?;
            for op in &a.operations {
                match op {
                    AlterTableOperation::AddColumn { .. } => steps.push(Step::AddColumn),
                    AlterTableOperation::DropColumn { column_names, .. } => {
                        for c in column_names {
                            steps.push(Step::DropColumn(name.clone(), column(c)));
                        }
                    }
                    AlterTableOperation::RenameColumn {
                        old_column_name,
                        new_column_name,
                    } => steps.push(Step::RenameColumn(
                        name.clone(),
                        column(old_column_name),
                        column(new_column_name),
                    )),
                    AlterTableOperation::RenameTable {
                        table_name: RenameTableNameKind::As(to) | RenameTableNameKind::To(to),
                    } => {
                        let to = table(to)?;
                        steps.push(Step::RenameTable(name, to.clone()));
                        name = to;
                    }
                    _ => return None,
                }
            }
        }
        _ => return None,
    }
    Some(())
}
