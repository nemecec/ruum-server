//! Classes that follow the data (card MAIL-1, findings DATABASES-2 and DATABASES-4).
//!
//! A class is a fact beside the data. Two operations move data without a person who gives the
//! classes again:
//!
//! - **A restore** brings back columns as they were at the restore point. The catalog sync takes
//!   a column that was renamed, retyped or dropped since then for another column and clears its
//!   class, and "unconfirmed" is `personal`: weaker than `secret` for people with `view`. So a
//!   restore point keeps the confirmed classes ([`KeptClass`]), and the restore gives them back
//!   ([`apply_kept`]): the stricter of the class then and the class now wins, and `secret` comes
//!   back also on a column that the sync cleared. Decision 0004-5 b (a renamed column loses its
//!   class) still holds for a migration, where the author or the approval gives the new class in
//!   the same step.
//! - **A masked branch** holds the values as the classes of its source allowed them when it was
//!   made ([`MaskedColumn`]). When a class of the source becomes stricter later, the branch still
//!   holds clearer values ([`DatabaseService::outdated_columns`]): its own class is raised
//!   ([`DatabaseService::raise_branches`]), and the previews of apps stop using it
//!   (`crate::apps::bindings::database`).

use super::*;
use crate::databases::DatabaseRow;
use crate::databases::query::postgres_mask::{ClassMap, stricter};
use crate::providers::DataCopy;
use ruum_dbengine::{MaskAs, MaskPlan};

/// A class that a person confirmed, kept apart from the column store
/// (`database_restore_points.column_classes`). Names and IDs only, never a value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptClass {
    pub schema: String,
    pub table: String,
    pub column: String,
    /// The place of the column in the engine (Postgres). A copy by `TEMPLATE` keeps it, so it
    /// finds the column in a restored database whatever its name is now.
    #[serde(default)]
    pub rel_oid: Option<u32>,
    #[serde(default)]
    pub attnum: Option<i16>,
    pub class: DataClass,
    pub by: UserId,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// Nobody confirmed the column itself: it followed a parent table that is `secret` (a
    /// partition; [`ColumnRow::follows_parent`]).
    #[serde(default)]
    pub inherited: bool,
}

impl KeptClass {
    /// Whether this is the class of `row`: the same place in the engine, or the same name.
    fn is_of(&self, row: &ColumnRow) -> bool {
        let place = row
            .identity
            .is_some_and(|i| self.rel_oid == Some(i.rel_oid) && self.attnum == Some(i.attnum));
        place
            || (self.schema == row.column.schema
                && self.table == row.column.table
                && self.column == row.column.column)
    }
}

/// The confirmation as `secret` that an unconfirmed column follows, of its parents or theirs.
fn secret_above<'a>(
    places: &HashMap<(u32, &str), &'a ColumnRow>,
    row: &ColumnRow,
) -> Option<&'a Confirmation> {
    if row.confirmed.is_some() || !row.follows_parent {
        return None;
    }
    let mut todo = row.parents.clone();
    let mut seen = HashSet::new();
    while let Some(oid) = todo.pop() {
        if !seen.insert(oid) {
            continue;
        }
        let Some(parent) = places.get(&(oid, row.column.column.as_str())) else {
            continue;
        };
        match &parent.confirmed {
            Some(c) if c.class == DataClass::Secret => return Some(c),
            None if parent.follows_parent => todo.extend(&parent.parents),
            _ => {}
        }
    }
    None
}

/// The confirmed classes of `rows`, and `secret` for a column that follows a secret one of its
/// parent table: in a new database nothing follows ([`first_rows`]), so a partition of a secret
/// column would be `personal` there.
pub fn kept_classes<'a>(rows: impl IntoIterator<Item = &'a ColumnRow>) -> Vec<KeptClass> {
    let mut rows: Vec<&ColumnRow> = rows.into_iter().collect();
    // Dropped rows first: a live row at the same place wins.
    rows.sort_by_key(|r| r.is_live());
    let places: HashMap<(u32, &str), &ColumnRow> = rows
        .iter()
        .filter_map(|r| {
            r.identity
                .map(|i| ((i.rel_oid, r.column.column.as_str()), *r))
        })
        .collect();
    rows.iter()
        .filter_map(|r| {
            let c = r.confirmed.as_ref().or_else(|| secret_above(&places, r))?;
            Some(KeptClass {
                schema: r.column.schema.clone(),
                table: r.column.table.clone(),
                column: r.column.column.clone(),
                rel_oid: r.identity.map(|i| i.rel_oid),
                attnum: r.identity.map(|i| i.attnum),
                class: c.class,
                by: c.by,
                at: c.at,
                inherited: r.confirmed.is_none(),
            })
        })
        .collect()
}

/// Gives the live `rows` of a restored database the `kept` classes, as confirmations of the
/// manifest version `version`:
///
/// - a confirmed column takes the stricter of its class and the kept one, because the data is as
///   old as the kept class;
/// - an unconfirmed column takes `secret` only. It counts as `personal`, so a kept `personal` or
///   `normal` would add nothing, or make it weaker than a person who saw the change would. One that
///   follows its parent table can count as `normal`, so it takes `personal` too;
/// - a column that still follows its parent takes no class that it only inherited: the parent has it.
///
/// When more than one kept class fits a column, the strictest counts. Returns what it changed.
pub fn apply_kept(
    rows: &mut [ColumnRow],
    kept: &[KeptClass],
    version: VersionId,
) -> Vec<(ColumnRef, DataClass)> {
    let mut raised = Vec::new();
    for row in rows.iter_mut().filter(|r| r.is_live()) {
        let fits = |k: &&KeptClass| k.is_of(row) && !(k.inherited && row.follows_parent);
        let Some(k) = kept.iter().filter(fits).reduce(|a, b| {
            if stricter(a.class, b.class) == a.class {
                a
            } else {
                b
            }
        }) else {
            continue;
        };
        let raise = match &row.confirmed {
            Some(c) => stricter(c.class, k.class) != c.class,
            None if row.follows_parent => k.class != DataClass::Normal,
            None => k.class == DataClass::Secret,
        };
        if !raise {
            continue;
        }
        row.confirmed = Some(Confirmation {
            class: k.class,
            by: k.by,
            at: k.at,
            version,
        });
        row.unconfirmed_reason = None;
        raised.push((row.column.clone(), k.class));
    }
    raised
}

/// [`plan_with_manifest`] and then [`apply_kept`], for [`ColumnStore::keep_classes`]. The last value says
/// whether the rows changed.
pub(super) fn plan_kept(
    existing: &[ColumnRow],
    manifest: Option<&HashMap<String, DataClass>>,
    live: &[LiveColumn],
    kept: &[KeptClass],
    version: VersionId,
    now: OffsetDateTime,
) -> (Vec<ColumnRow>, Vec<(ColumnRef, DataClass)>, bool) {
    let p = plan_with_manifest(existing, manifest, live, now);
    let mut rows = p.rows;
    let raised = apply_kept(&mut rows, kept, version);
    let changed = p.outcome.rows_changed || !raised.is_empty();
    (rows, raised, changed)
}

impl MemoryColumnStore {
    /// The rows of a database, for [`crate::databases::MemoryDatabaseStore`], which keeps their
    /// classes with a restore point.
    pub(crate) fn rows_of(&self, tenant: TenantId, node: NodeId) -> Vec<ColumnRow> {
        self.lock()
            .get(&(tenant, node))
            .cloned()
            .unwrap_or_default()
    }
}

/// The class that a column of a masked branch was masked with (`databases.mask_plan`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaskedColumn {
    pub schema: String,
    pub table: String,
    pub column: String,
    pub class: DataClass,
}

/// Every column that `plan` knew, with the class it was masked with (`normal`: copied as it was).
pub fn masked_columns(plan: &MaskPlan) -> Vec<MaskedColumn> {
    plan.planned_from
        .iter()
        .flatten()
        .map(|p| MaskedColumn {
            schema: p.column.schema.clone(),
            table: p.column.table.clone(),
            column: p.column.column.clone(),
            class: match plan.columns.iter().find(|(c, _)| *c == p.column) {
                None => DataClass::Normal,
                Some((_, MaskAs::Pseudonym)) => DataClass::Personal,
                Some((_, MaskAs::Null)) => DataClass::Secret,
            },
        })
        .collect()
}

/// The columns of `was` whose class is stricter `now`, with that class. A column that the source
/// does not have any more, or that came later, is left out: a new migration on the live database
/// does not make its branches outdated.
fn tightened(was: &[MaskedColumn], now: &ClassMap) -> Vec<(ColumnRef, DataClass)> {
    was.iter()
        .filter_map(|m| {
            let class = now.class(&m.table, &m.column)?;
            (stricter(m.class, class) != m.class).then(|| {
                (
                    ColumnRef {
                        schema: m.schema.clone(),
                        table: m.table.clone(),
                        column: m.column.clone(),
                    },
                    class,
                )
            })
        })
        .collect()
}

impl DatabaseService {
    /// Makes the classes of `columns` in the manifest of `node` at least as strict as given, with
    /// a new manifest version by the system. The lens and the query API take the stricter of the
    /// manifest and the column store. True when the manifest changed.
    pub(in crate::databases) async fn raise_manifest_classes(
        &self,
        tenant: TenantId,
        node: NodeId,
        label: &str,
        columns: &[(ColumnRef, DataClass)],
    ) -> Result<bool> {
        let written = self
            .write_data_classes(&system_ctx(tenant), node, label, None, false, |dc| {
                let mut changed = false;
                for (column, class) in columns {
                    let key = data_class_key(column);
                    // A missing key counts as `personal`, except for a column that follows its
                    // parent table, so a missing key is written too.
                    let now = dc.get(&key).and_then(Value::as_str).and_then(parse_class);
                    if now.is_none_or(|now| stricter(now, *class) != now) {
                        dc.insert(key, Value::String(class_name(*class).into()));
                        changed = true;
                    }
                }
                changed
            })
            .await?;
        Ok(written.is_some())
    }

    /// The columns of the masked branch `branch` whose class on its source is stricter now than
    /// the class its data was masked with: the branch holds values of them that the class of now
    /// does not allow. `None` when nobody knows (a branch of an earlier release, one that is not
    /// masked, or one whose source is gone).
    pub async fn outdated_columns(
        &self,
        tenant: TenantId,
        branch: &DatabaseRow,
    ) -> Result<Option<Vec<(ColumnRef, DataClass)>>> {
        let d = &self.deps;
        let (Some(source), Some(DataCopy::Masked)) = (branch.branch_of, branch.branch_data) else {
            return Ok(None);
        };
        let Some(was) = d.store.masked_as(tenant, branch.node_id).await? else {
            return Ok(None);
        };
        // A source that is gone has no class to compare with; an error here would stop the whole
        // binding repair of the tenant.
        let Some(typed) = d.typed.get(tenant, source).await? else {
            return Ok(None);
        };
        let manifest = d
            .store
            .manifest(tenant, typed.desired_version)
            .await?
            .ok_or_else(|| Error::Internal(format!("database {source} has no manifest")))?;
        let now = crate::databases::query::class_map_from(
            &*d.columns,
            tenant,
            source,
            branch.engine,
            &manifest,
        )
        .await?;
        Ok(Some(tightened(&was, &now)))
    }

    /// Raises the classes of the masked branches of `source` to those of `source` where they
    /// became stricter after the branch was made ([`Self::outdated_columns`]), and rebuilds their
    /// lens. A branch that fails is logged; the scheduled sync ([`run_scheduled_sync`]) tries
    /// again. Returns how many branches changed.
    pub async fn raise_branches(&self, tenant: TenantId, source: NodeId) -> Result<usize> {
        let mut raised = 0;
        for row in self.deps.store.list_tenant(tenant).await? {
            if row.branch_of != Some(source) {
                continue;
            }
            match self.raise_branch(tenant, &row).await {
                Ok(changed) => raised += usize::from(changed),
                // A branch in the trash takes no manifest; nobody reads it there.
                Err(Error::Api(e)) if e.code == ErrorCode::Conflict => {
                    tracing::debug!(%tenant, branch = %row.node_id, "a branch keeps its classes for now")
                }
                Err(e) => tracing::warn!(
                    %tenant,
                    branch = %row.node_id,
                    error = %crate::providers::store::error_text(&e),
                    "the classes of a branch were not raised"
                ),
            }
        }
        Ok(raised)
    }

    async fn raise_branch(&self, tenant: TenantId, branch: &DatabaseRow) -> Result<bool> {
        let mut columns = match self.outdated_columns(tenant, branch).await? {
            Some(c) if !c.is_empty() => c,
            _ => return Ok(false),
        };
        // Only the columns that the branch still has with their class. The catalog sync removes
        // the manifest key of any other column ([`stale_keys`]), so a key for it would be
        // written and removed again in every round, each time with a manifest version.
        let rows = self.deps.columns.list(tenant, branch.node_id).await?;
        columns.retain(|(c, _)| {
            rows.iter().any(|r| {
                r.is_live()
                    && r.column == *c
                    && !r
                        .unconfirmed_reason
                        .is_some_and(UnconfirmedReason::is_reset)
            })
        });
        let changed = self
            .raise_manifest_classes(
                tenant,
                branch.node_id,
                "classes made stricter on the source",
                &columns,
            )
            .await?;
        if changed {
            self.deps
                .masking
                .classes_changed(tenant, branch.node_id)
                .await?;
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruum_dbengine::{ColumnIdentity, PlannedColumn};

    fn live(column: &str, attnum: i16, type_oid: u32) -> LiveColumn {
        LiveColumn {
            column: name(column),
            data_type: "text".into(),
            identity: Some(ColumnIdentity {
                rel_oid: 100,
                attnum,
                type_oid,
                definition: None,
            }),
            parents: Vec::new(),
        }
    }

    fn name(column: &str) -> ColumnRef {
        ColumnRef {
            schema: "public".into(),
            table: "users".into(),
            column: column.into(),
        }
    }

    /// The rows of `live`, each confirmed with its class.
    fn confirmed(live: &[(LiveColumn, DataClass)], version: VersionId) -> Vec<ColumnRow> {
        let columns: Vec<LiveColumn> = live.iter().map(|(l, _)| l.clone()).collect();
        let mut rows = plan(&[], &columns, crate::now()).rows;
        for r in &mut rows {
            let class = live.iter().find(|(l, _)| l.column == r.column).unwrap().1;
            r.confirmed = Some(Confirmation {
                class,
                by: UserId::new(),
                at: crate::now(),
                version,
            });
            r.unconfirmed_reason = None;
        }
        rows
    }

    fn class_of(rows: &[ColumnRow], column: &str) -> DataClass {
        effective_class(
            rows.iter()
                .find(|r| r.is_live() && r.column == name(column))
                .unwrap(),
        )
    }

    /// DATABASES-2: a secret column that was renamed, retyped or dropped after the point is
    /// secret again after the restore; without the kept classes it is `personal`.
    #[test]
    fn a_restored_secret_stays_secret() {
        let v = VersionId::new();
        let now = crate::now();
        let then = vec![live("id", 1, 23), live("token", 2, 25)];
        let before = confirmed(
            &[
                (then[0].clone(), DataClass::Normal),
                (then[1].clone(), DataClass::Secret),
            ],
            v,
        );
        let kept = kept_classes(&before);
        for (what, since) in [
            ("renamed", vec![live("id", 1, 23), live("api_token", 2, 25)]),
            ("retyped", vec![live("id", 1, 23), live("token", 2, 17)]),
            ("dropped", vec![live("id", 1, 23)]),
        ] {
            let changed = plan(&before, &since, now).rows;
            let without = plan(&changed, &then, now).rows;
            assert_eq!(class_of(&without, "token"), DataClass::Personal, "{what}");
            let (rows, raised, _) = plan_kept(&changed, None, &then, &kept, v, now);
            assert_eq!(class_of(&rows, "token"), DataClass::Secret, "{what}");
            assert_eq!(raised, vec![(name("token"), DataClass::Secret)], "{what}");
            assert_eq!(class_of(&rows, "id"), DataClass::Normal, "{what}");
        }
        // Into a new node: no rows yet. The secret comes back; `normal` waits for a person.
        let (rows, _, changed) = plan_kept(&[], None, &then, &kept, v, now);
        assert!(changed);
        assert_eq!(class_of(&rows, "token"), DataClass::Secret);
        assert_eq!(class_of(&rows, "id"), DataClass::Personal);
    }

    /// The stricter of then and now: a class that was relaxed after the point does not hold for
    /// the older data, and a kept weaker class never relaxes one of today.
    #[test]
    fn the_stricter_class_of_then_and_now_wins() {
        let v = VersionId::new();
        let col = live("note", 1, 25);
        for (then, today, want) in [
            (DataClass::Secret, DataClass::Normal, DataClass::Secret),
            (DataClass::Personal, DataClass::Normal, DataClass::Personal),
            (DataClass::Normal, DataClass::Secret, DataClass::Secret),
            (DataClass::Normal, DataClass::Normal, DataClass::Normal),
        ] {
            let kept = kept_classes(&confirmed(&[(col.clone(), then)], v));
            let mut rows = confirmed(&[(col.clone(), today)], v);
            let raised = apply_kept(&mut rows, &kept, v);
            assert_eq!(class_of(&rows, "note"), want, "{then:?} {today:?}");
            assert_eq!(raised.is_empty(), want == today);
        }
    }

    /// A partition follows a secret column of its table. In a new database nothing follows, so the
    /// partition keeps the class itself; in place it goes on to follow.
    #[test]
    fn a_partition_of_a_secret_column_stays_secret() {
        let v = VersionId::new();
        let now = crate::now();
        let parent = live("token", 1, 25);
        let mut part = live("token", 1, 25);
        part.column.table = "users_1".into();
        part.identity.as_mut().unwrap().rel_oid = 200;
        part.parents = vec![100];
        let both = vec![parent, part.clone()];
        let mut rows = plan(&[], &both, now).rows;
        let of = |rows: &[ColumnRow]| {
            let class = |table: &str| {
                resolved_classes(rows, None)
                    .into_iter()
                    .find(|(c, _)| c.table == table)
                    .unwrap()
                    .1
            };
            (class("users"), class("users_1"))
        };
        for r in rows.iter_mut().filter(|r| r.parents.is_empty()) {
            r.confirmed = Some(Confirmation {
                class: DataClass::Secret,
                by: UserId::new(),
                at: now,
                version: v,
            });
            r.unconfirmed_reason = None;
        }
        assert_eq!(of(&rows), (DataClass::Secret, DataClass::Secret));
        let kept = kept_classes(&rows);
        let fresh = first_rows(&[], None, &both, now);
        let (new, _, _) = plan_kept(&fresh, None, &both, &kept, v, now);
        assert_eq!(of(&new), (DataClass::Secret, DataClass::Secret));
        let (same, raised, changed) = plan_kept(&rows, None, &both, &kept, v, now);
        assert!(!changed && raised.is_empty(), "{raised:?}");
        assert!(
            same.iter()
                .any(|r| r.column == part.column && r.follows_parent && r.confirmed.is_none())
        );
    }

    #[test]
    fn kept_classes_read_back() {
        let kept = kept_classes(&confirmed(
            &[(live("token", 2, 25), DataClass::Secret)],
            VersionId::new(),
        ));
        let json = serde_json::to_value(&kept).unwrap();
        let back: Vec<KeptClass> = serde_json::from_value(json).unwrap();
        assert_eq!(back, kept);
    }

    /// DATABASES-4: only a stricter class of a column that both have makes a branch outdated.
    #[test]
    fn a_branch_is_outdated_by_a_stricter_class_only() {
        let planned = |c: &str| PlannedColumn {
            column: name(c),
            identity: None,
        };
        let was = masked_columns(&MaskPlan {
            columns: vec![
                (name("email"), MaskAs::Pseudonym),
                (name("token"), MaskAs::Null),
            ],
            planned_from: Some(vec![
                planned("note"),
                planned("email"),
                planned("token"),
                planned("gone"),
            ]),
        });
        assert_eq!(
            was.iter().map(|m| m.class).collect::<Vec<_>>(),
            vec![
                DataClass::Normal,
                DataClass::Personal,
                DataClass::Secret,
                DataClass::Normal
            ]
        );
        let mut now = ClassMap::default();
        now.add("users", "note", DataClass::Normal);
        now.add("users", "email", DataClass::Normal);
        now.add("users", "token", DataClass::Secret);
        now.add("users", "new", DataClass::Secret);
        assert!(tightened(&was, &now).is_empty());
        now.add("users", "note", DataClass::Personal);
        now.add("users", "email", DataClass::Secret);
        assert_eq!(
            tightened(&was, &now),
            vec![
                (name("note"), DataClass::Personal),
                (name("email"), DataClass::Secret)
            ]
        );
    }
}
