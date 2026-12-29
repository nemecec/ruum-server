//! Tests of the column classes: the planner rules, the suggester, the store conformance on
//! memory and Postgres, the service on the in-memory services, and the identity rules on the
//! Postgres engine (`RUUM_DBHOST_URL`; skipped without it, except in CI).

use super::*;
use crate::databases::tests::{World, ctx, settled, world};
use crate::databases::{CreateDatabase, DatabaseParts, Engines, NODE_TYPE, PROVIDER_ID, install};
use crate::nodes::OnConflict;
use crate::privacy::RecordingMaskingRules;
use crate::providers::ProviderState;
use crate::{Services, UserId};
use ruum_dbengine::{
    DatabaseEngine, MigrationRequest, RoleKind, RoleRef, StatementMode, StatementRequest,
};
use time::macros::datetime;

const T0: OffsetDateTime = datetime!(2026-11-08 10:00 UTC);
const T1: OffsetDateTime = datetime!(2026-11-08 11:00 UTC);
const T2: OffsetDateTime = datetime!(2026-11-08 12:00 UTC);

fn cref(schema: &str, table: &str, column: &str) -> ColumnRef {
    ColumnRef {
        schema: schema.into(),
        table: table.into(),
        column: column.into(),
    }
}

fn pg_col(table: &str, column: &str, rel: u32, attnum: i16, ty: u32) -> LiveColumn {
    LiveColumn {
        column: cref("public", table, column),
        data_type: format!("type{ty}"),
        identity: Some(ColumnIdentity {
            rel_oid: rel,
            attnum,
            type_oid: ty,
            definition: None,
        }),
        parents: vec![],
        view: false,
    }
}

/// A column of a child table of the relations `parents`.
fn child_col(table: &str, column: &str, rel: u32, attnum: i16, parents: &[u32]) -> LiveColumn {
    LiveColumn {
        parents: parents.to_vec(),
        ..pg_col(table, column, rel, attnum, 25)
    }
}

/// A column of a view (or a generated column) with the hash of its definition.
fn computed_col(table: &str, column: &str, rel: u32, attnum: i16, definition: i64) -> LiveColumn {
    let mut c = pg_col(table, column, rel, attnum, 25);
    if let Some(i) = c.identity.as_mut() {
        i.definition = Some(definition);
    }
    c
}

fn lite_col(table: &str, column: &str, ty: &str) -> LiveColumn {
    LiveColumn {
        column: cref("main", table, column),
        data_type: ty.into(),
        identity: None,
        parents: vec![],
        view: false,
    }
}

fn confirm_row(rows: &mut [ColumnRow], c: &ColumnRef, class: DataClass) {
    let r = rows
        .iter_mut()
        .find(|r| &r.column == c && r.is_live())
        .unwrap();
    r.confirmed = Some(Confirmation {
        class,
        by: UserId(uuid::Uuid::now_v7()),
        at: T0,
        version: VersionId::new(),
    });
    r.unconfirmed_reason = None;
}

fn row<'a>(rows: &'a [ColumnRow], c: &ColumnRef) -> &'a ColumnRow {
    let found: Vec<&ColumnRow> = rows.iter().filter(|r| &r.column == c).collect();
    assert_eq!(found.len(), 1, "exactly one row of {c:?}: {rows:#?}");
    found[0]
}

// ------------------------------------------------------------------------- the planner

#[test]
fn new_columns_are_unconfirmed_and_personal() {
    let live = [
        pg_col("people", "email", 10, 1, 25),
        pg_col("people", "id", 10, 2, 23),
    ];
    let p = plan(&[], &live, T0);
    assert_eq!(p.outcome.new.len(), 2);
    assert!(p.outcome.classes_changed());
    for r in &p.rows {
        assert_eq!(r.unconfirmed_reason, Some(UnconfirmedReason::New));
        assert!(r.confirmed.is_none());
        assert_eq!(effective_class(r), DataClass::Personal);
    }
    let email = row(&p.rows, &cref("public", "people", "email"));
    let s = email.suggestion.as_ref().expect("the rules suggest email");
    assert_eq!(s.class, DataClass::Personal);
    assert_eq!(s.by, system_actor());
    // A suggestion never changes the effective class.
    assert_eq!(effective_class(email), DataClass::Personal);
    let spec = lens_spec(&p.rows);
    assert_eq!(
        spec.class_of(&cref("public", "people", "id")),
        DataClass::Personal
    );
}

#[test]
fn an_unchanged_column_keeps_its_class() {
    let live = [pg_col("t", "a", 10, 1, 25)];
    let mut rows = plan(&[], &live, T0).rows;
    confirm_row(&mut rows, &cref("public", "t", "a"), DataClass::Normal);
    let p = plan(&rows, &live, T1);
    assert!(!p.outcome.classes_changed());
    assert!(!p.outcome.rows_changed);
    assert_eq!(p.rows, rows);
    assert_eq!(
        lens_spec(&p.rows).class_of(&cref("public", "t", "a")),
        DataClass::Normal
    );
}

#[test]
fn a_rename_resets_the_class() {
    let mut rows = plan(&[], &[pg_col("t", "a", 10, 1, 25)], T0).rows;
    confirm_row(&mut rows, &cref("public", "t", "a"), DataClass::Normal);
    let p = plan(&rows, &[pg_col("t", "b", 10, 1, 25)], T1);
    let b = row(&p.rows, &cref("public", "t", "b"));
    assert_eq!(b.unconfirmed_reason, Some(UnconfirmedReason::Renamed));
    assert!(b.confirmed.is_none());
    assert_eq!(effective_class(b), DataClass::Personal);
    assert_eq!(b.first_seen_at, T0, "the same column, so first seen stays");
    assert!(p.rows.iter().all(|r| r.column.column != "a"));
    assert_eq!(
        p.outcome.reset,
        vec![Reset {
            column: cref("public", "t", "b"),
            previous: cref("public", "t", "a"),
            reason: UnconfirmedReason::Renamed,
            old_class: Some(DataClass::Normal),
        }]
    );
}

#[test]
fn a_table_rename_resets_every_column() {
    let live = [pg_col("t", "a", 10, 1, 25), pg_col("t", "b", 10, 2, 25)];
    let mut rows = plan(&[], &live, T0).rows;
    confirm_row(&mut rows, &cref("public", "t", "a"), DataClass::Normal);
    confirm_row(&mut rows, &cref("public", "t", "b"), DataClass::Secret);
    let p = plan(
        &rows,
        &[pg_col("u", "a", 10, 1, 25), pg_col("u", "b", 10, 2, 25)],
        T1,
    );
    assert_eq!(p.outcome.reset.len(), 2);
    assert!(p.rows.iter().all(|r| r.confirmed.is_none()));
}

#[test]
fn a_retype_resets_the_class() {
    let mut rows = plan(&[], &[pg_col("t", "a", 10, 1, 23)], T0).rows;
    confirm_row(&mut rows, &cref("public", "t", "a"), DataClass::Normal);
    let p = plan(&rows, &[pg_col("t", "a", 10, 1, 25)], T1);
    let a = row(&p.rows, &cref("public", "t", "a"));
    assert_eq!(a.unconfirmed_reason, Some(UnconfirmedReason::Retyped));
    assert!(a.confirmed.is_none());
}

/// Review-Q-2-1 F-1: `CREATE OR REPLACE VIEW` (or a changed generated expression, or a
/// function replaced in place) keeps `rel_oid`, `attnum` and `type_oid`; a changed definition
/// resets the class, also of a column confirmed `normal`, and an unchanged one keeps it. A row
/// from before the store kept definitions resets once.
#[test]
fn a_redefined_computed_column_resets_the_class() {
    let n = cref("public", "x", "n");
    let mut rows = plan(&[], &[computed_col("x", "n", 30, 2, 7)], T0).rows;
    confirm_row(&mut rows, &n, DataClass::Normal);
    let same = plan(&rows, &[computed_col("x", "n", 30, 2, 7)], T1);
    assert!(!same.outcome.classes_changed());
    assert_eq!(
        row(&same.rows, &n).confirmed.as_ref().map(|c| c.class),
        Some(DataClass::Normal)
    );
    let p = plan(&rows, &[computed_col("x", "n", 30, 2, 8)], T1);
    let r = row(&p.rows, &n);
    assert_eq!(r.unconfirmed_reason, Some(UnconfirmedReason::Redefined));
    assert!(r.confirmed.is_none());
    assert_eq!(effective_class(r), DataClass::Personal);
    assert_eq!(r.identity.and_then(|i| i.definition), Some(8));
    assert_eq!(p.outcome.reset.len(), 1);
    assert!(UnconfirmedReason::Redefined.is_reset());
    assert_eq!(
        UnconfirmedReason::parse("redefined"),
        Some(UnconfirmedReason::Redefined)
    );
    // A row without a definition (before migration 0012) and a live hash: reset once.
    let mut old = plan(&[], &[pg_col("x", "n", 30, 2, 25)], T0).rows;
    confirm_row(&mut old, &n, DataClass::Normal);
    let p = plan(&old, &[computed_col("x", "n", 30, 2, 7)], T1);
    assert_eq!(
        row(&p.rows, &n).unconfirmed_reason,
        Some(UnconfirmedReason::Redefined)
    );
}

/// Backlog S-20: a view over a string-body function reads its tables by name. When two tables swap
/// their names, or a column is dropped and added again, no name and no definition changes, and the
/// view still computes from other data: its confirmation ends. A new column alone ends nothing.
#[test]
fn a_name_that_moved_resets_the_computed_columns() {
    let n = cref("public", "x", "n");
    let live = |t, u, attnum| {
        [
            pg_col("t", "a", t, attnum, 25),
            pg_col("u", "a", u, 1, 25),
            computed_col("x", "n", 30, 1, 7),
        ]
    };
    let mut rows = plan(&[], &live(10, 11, 1), T0).rows;
    confirm_row(&mut rows, &n, DataClass::Normal);
    for (what, now) in [
        ("two tables swapped", live(11, 10, 1)),
        ("a table made again", live(12, 11, 1)),
        ("a column made again", live(10, 11, 2)),
    ] {
        let p = plan(&rows, &now, T1);
        let r = row(&p.rows, &n);
        assert_eq!(
            (r.confirmed.is_none(), r.unconfirmed_reason),
            (true, Some(UnconfirmedReason::Redefined)),
            "{what}"
        );
    }
    let mut more = live(10, 11, 1).to_vec();
    more.push(pg_col("t", "b", 10, 2, 25));
    let p = plan(&rows, &more, T1);
    assert!(p.outcome.reset.is_empty(), "{:?}", p.outcome);
}

/// Backlog S-20: unconfirmed is `personal`, which people with `view` read; so a computed column
/// that somebody made `secret` (in the store or in the manifest) stays `secret` when only its
/// definition changed. Another type is another column: that resets.
#[test]
fn a_redefined_secret_column_stays_secret() {
    let n = cref("public", "x", "n");
    let mut rows = plan(&[], &[computed_col("x", "n", 30, 2, 7)], T0).rows;
    let live = [computed_col("x", "n", 30, 2, 8)];
    confirm_row(&mut rows, &n, DataClass::Secret);
    let p = plan(&rows, &live, T1);
    let r = row(&p.rows, &n);
    assert_eq!(effective_class(r), DataClass::Secret);
    assert_eq!(r.identity.and_then(|i| i.definition), Some(8));
    assert!(p.outcome.reset.is_empty(), "{:?}", p.outcome);
    let mut retyped = live.clone();
    retyped[0].identity.as_mut().unwrap().type_oid = 23;
    assert_eq!(plan(&rows, &retyped, T1).outcome.reset.len(), 1);
    // Only the manifest says `secret`: the row keeps its confirmation, and with it the key counts.
    confirm_row(&mut rows, &n, DataClass::Normal);
    let manifest = HashMap::from([(data_class_key(&n), DataClass::Secret)]);
    let kept = plan_with_manifest(&rows, Some(&manifest), &live, None, T1);
    assert!(kept.outcome.reset.is_empty(), "{:?}", kept.outcome);
    let manifest = HashMap::from([(data_class_key(&n), DataClass::Normal)]);
    let reset = plan_with_manifest(&rows, Some(&manifest), &live, None, T1);
    assert_eq!(reset.outcome.reset.len(), 1, "{:?}", reset.outcome);
    // A person marks the column that was reset: the key stays over the next sync and definition.
    let key = data_class_key(&n);
    let live = [computed_col("x", "n", 30, 2, 9)];
    for (class, stays) in [(DataClass::Secret, true), (DataClass::Normal, false)] {
        let manifest = HashMap::from([(key.clone(), class)]);
        let next = plan_with_manifest(&reset.rows, Some(&manifest), &live, None, T2).rows;
        let head = json!({ key.as_str(): class_name(class) });
        assert_eq!(
            stale_keys(head.as_object().unwrap(), &next).is_empty(),
            stays
        );
        let lens = resolved_classes(&next, Some(&manifest));
        assert!(!stays || lens[0].1 == DataClass::Secret);
    }
}

#[test]
fn a_table_swap_resets_the_class() {
    let mut rows = plan(&[], &[pg_col("t", "a", 10, 1, 25)], T0).rows;
    confirm_row(&mut rows, &cref("public", "t", "a"), DataClass::Normal);
    // Another table took the name `t` (rename t to old, rename new to t): another rel_oid.
    let p = plan(
        &rows,
        &[pg_col("t", "a", 11, 1, 25), pg_col("old", "a", 10, 1, 25)],
        T1,
    );
    let t = row(&p.rows, &cref("public", "t", "a"));
    assert_eq!(t.unconfirmed_reason, Some(UnconfirmedReason::TableChanged));
    assert!(t.confirmed.is_none());
    let old = row(&p.rows, &cref("public", "old", "a"));
    assert_eq!(old.unconfirmed_reason, Some(UnconfirmedReason::Renamed));
    assert!(old.confirmed.is_none());
}

#[test]
fn a_drop_and_add_of_the_same_name_resets_the_class() {
    let mut rows = plan(&[], &[pg_col("t", "a", 10, 1, 25)], T0).rows;
    confirm_row(&mut rows, &cref("public", "t", "a"), DataClass::Normal);
    // In one step: a new attnum in the same table.
    let p = plan(&rows, &[pg_col("t", "a", 10, 2, 25)], T1);
    let a = row(&p.rows, &cref("public", "t", "a"));
    assert_eq!(a.unconfirmed_reason, Some(UnconfirmedReason::Recreated));
    assert!(a.confirmed.is_none());
    // In two steps: the dropped row is overwritten, never a second row of the key.
    let dropped = plan(&rows, &[], T1);
    assert_eq!(dropped.outcome.dropped, vec![cref("public", "t", "a")]);
    let d = row(&dropped.rows, &cref("public", "t", "a"));
    assert_eq!(d.dropped_at, Some(T1));
    let back = plan(&dropped.rows, &[pg_col("t", "a", 10, 3, 25)], T2);
    let a = row(&back.rows, &cref("public", "t", "a"));
    assert!(a.is_live());
    assert_eq!(a.unconfirmed_reason, Some(UnconfirmedReason::Recreated));
    assert!(a.confirmed.is_none());
}

#[test]
fn a_rename_onto_a_dropped_name_takes_the_row() {
    let live = [pg_col("t", "a", 10, 1, 25), pg_col("t", "b", 10, 2, 25)];
    let mut rows = plan(&[], &live, T0).rows;
    confirm_row(&mut rows, &cref("public", "t", "a"), DataClass::Normal);
    confirm_row(&mut rows, &cref("public", "t", "b"), DataClass::Normal);
    let after_drop = plan(&rows, &[pg_col("t", "a", 10, 1, 25)], T1).rows;
    let p = plan(&after_drop, &[pg_col("t", "b", 10, 1, 25)], T2);
    let b = row(&p.rows, &cref("public", "t", "b"));
    assert!(b.is_live());
    assert_eq!(b.unconfirmed_reason, Some(UnconfirmedReason::Renamed));
    assert!(b.confirmed.is_none());
    assert_eq!(p.rows.len(), 1, "{:#?}", p.rows);
}

#[test]
fn swapped_names_reset_both_columns() {
    let live = [pg_col("t", "a", 10, 1, 25), pg_col("t", "b", 10, 2, 25)];
    let mut rows = plan(&[], &live, T0).rows;
    confirm_row(&mut rows, &cref("public", "t", "a"), DataClass::Normal);
    confirm_row(&mut rows, &cref("public", "t", "b"), DataClass::Secret);
    let p = plan(
        &rows,
        &[pg_col("t", "a", 10, 2, 25), pg_col("t", "b", 10, 1, 25)],
        T1,
    );
    assert_eq!(p.rows.len(), 2);
    for r in &p.rows {
        assert_eq!(r.unconfirmed_reason, Some(UnconfirmedReason::Renamed));
        assert!(r.confirmed.is_none());
    }
}

#[test]
fn sqlite_matches_by_name() {
    let live = [lite_col("plants", "latin_name", "text")];
    let mut rows = plan(&[], &live, T0).rows;
    confirm_row(
        &mut rows,
        &cref("main", "plants", "latin_name"),
        DataClass::Normal,
    );
    let same = plan(&rows, &live, T1);
    assert!(!same.outcome.classes_changed());
    let retyped = plan(&rows, &[lite_col("plants", "latin_name", "blob")], T1);
    assert_eq!(
        row(&retyped.rows, &cref("main", "plants", "latin_name")).unconfirmed_reason,
        Some(UnconfirmedReason::Retyped)
    );
    // A rename on SQLite: the old name is dropped, the new one is new (unconfirmed either way).
    let renamed = plan(&rows, &[lite_col("plants", "botanical_name", "text")], T1);
    assert_eq!(
        renamed.outcome.dropped,
        vec![cref("main", "plants", "latin_name")]
    );
    assert_eq!(
        renamed.outcome.new,
        vec![cref("main", "plants", "botanical_name")]
    );
    assert_eq!(
        lens_spec(&renamed.rows).class_of(&cref("main", "plants", "botanical_name")),
        DataClass::Personal
    );
}

#[test]
fn only_the_user_schema_is_synced() {
    use ruum_dbengine::{CatalogColumn, CatalogTable, RelationKind};
    let table = |schema: &str, name: &str| CatalogTable {
        oid: None,
        schema: schema.into(),
        name: name.into(),
        kind: RelationKind::Table,
        columns: vec![CatalogColumn {
            name: "srid".into(),
            data_type: "integer".into(),
            nullable: false,
            identity: None,
        }],
        primary_key: vec![],
        foreign_keys: vec![],
        parents: vec![],
    };
    let catalog = Catalog {
        tables: vec![
            table("public", "plants"),
            table("extensions", "spatial_ref_sys"),
            table("ruum_meta", "lens"),
            table("other", "t"),
        ],
    };
    let live = live_columns(&catalog, user_schema(EngineKind::Postgres));
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].column, cref("public", "plants", "srid"));
    assert!(live_columns(&catalog, user_schema(EngineKind::Sqlite)).is_empty());
}

fn class_in(rows: &[ColumnRow], table: &str, column: &str) -> DataClass {
    lens_spec(rows).class_of(&cref("public", table, column))
}

/// Deep review 1, SQL-3: a table that existed and is attached later keeps its own classes, and
/// the parent gets the strictest class of its descendants, also of an unconfirmed column.
#[test]
fn an_attached_table_keeps_its_classes_and_tightens_the_parent() {
    let apart = [
        pg_col("directory", "name", 10, 1, 25),
        pg_col("directory", "email", 10, 2, 25),
        pg_col("directory", "pin", 10, 3, 25),
        pg_col("people", "name", 20, 1, 25),
        pg_col("people", "email", 20, 2, 25),
        pg_col("people", "pin", 20, 3, 25),
    ];
    let mut rows = plan(&[], &apart, T0).rows;
    for c in ["name", "email", "pin"] {
        confirm_row(
            &mut rows,
            &cref("public", "directory", c),
            DataClass::Normal,
        );
    }
    confirm_row(
        &mut rows,
        &cref("public", "people", "name"),
        DataClass::Normal,
    );
    confirm_row(
        &mut rows,
        &cref("public", "people", "pin"),
        DataClass::Secret,
    );
    assert_eq!(class_in(&rows, "directory", "email"), DataClass::Normal);

    let attached = [
        apart[0].clone(),
        apart[1].clone(),
        apart[2].clone(),
        child_col("people", "name", 20, 1, &[10]),
        child_col("people", "email", 20, 2, &[10]),
        child_col("people", "pin", 20, 3, &[10]),
    ];
    let p = plan(&rows, &attached, T1);
    assert!(
        p.outcome.classes_changed(),
        "the lens is built again: {:?}",
        p.outcome
    );
    assert!(p.outcome.rows_changed);
    assert!(p.rows.iter().all(|r| !r.follows_parent));
    assert_eq!(class_in(&p.rows, "directory", "name"), DataClass::Normal);
    assert_eq!(class_in(&p.rows, "directory", "email"), DataClass::Personal);
    assert_eq!(class_in(&p.rows, "directory", "pin"), DataClass::Secret);
    assert_eq!(class_in(&p.rows, "people", "email"), DataClass::Personal);
    // The confirmation of the parent stays: after a detach its own class counts again.
    let again = plan(&p.rows, &attached, T1);
    assert!(!again.outcome.rows_changed, "{:?}", again.outcome);
    let detached = plan(&p.rows, &apart, T2);
    assert!(detached.outcome.classes_changed());
    assert_eq!(
        class_in(&detached.rows, "directory", "email"),
        DataClass::Normal
    );
}

/// Deep review 1, SQL-3 (the skeptic's correction): a new partition of a confirmed table takes
/// the parent's class, also below another partition, so it hides nothing.
#[test]
fn a_new_partition_follows_the_class_of_its_parent() {
    let parent = [
        pg_col("events", "id", 10, 1, 25),
        pg_col("events", "email", 10, 2, 25),
    ];
    let mut rows = plan(&[], &parent, T0).rows;
    confirm_row(
        &mut rows,
        &cref("public", "events", "id"),
        DataClass::Normal,
    );
    let mut live = parent.to_vec();
    live.extend([
        child_col("events_2027", "id", 20, 1, &[10]),
        child_col("events_2027", "email", 20, 2, &[10]),
        child_col("events_2027_01", "id", 30, 1, &[20]),
        child_col("events_2027_01", "email", 30, 2, &[20]),
    ]);
    let mut rows = plan(&rows, &live, T1).rows;
    for t in ["events", "events_2027", "events_2027_01"] {
        assert_eq!(class_in(&rows, t, "id"), DataClass::Normal, "{t}");
        assert_eq!(class_in(&rows, t, "email"), DataClass::Personal, "{t}");
    }
    // The manifest has no key for the partitions; the steps that need one get the parent's class.
    let manifest = HashMap::from([("public.events.id".to_string(), DataClass::Normal)]);
    let full = manifest_with_followers(&rows, &manifest);
    assert_eq!(full["public.events_2027_01.id"], DataClass::Normal);
    assert_eq!(full["public.events_2027_01.email"], DataClass::Personal);
    // A branch or a copy starts with the stricter class of the store and the manifest.
    let drifted = HashMap::from([
        ("public.events.id".to_string(), DataClass::Normal),
        ("public.events.email".to_string(), DataClass::Normal),
        ("public.gone.x".to_string(), DataClass::Normal),
    ]);
    let start = starting_classes(&rows, &drifted);
    assert_eq!(start["public.events.id"], DataClass::Normal);
    assert_eq!(start["public.events.email"], DataClass::Personal);
    assert!(!start.contains_key("public.gone.x"));
    // A class that the manifest took back holds for the whole tree.
    let taken_back = resolved_classes(&rows, Some(&HashMap::new()));
    assert!(taken_back.iter().all(|(_, k)| *k == DataClass::Personal));
    // A new column of the parent comes to every partition and follows too.
    live.extend([
        pg_col("events", "kind", 10, 3, 25),
        child_col("events_2027", "kind", 20, 3, &[10]),
        child_col("events_2027_01", "kind", 30, 3, &[20]),
    ]);
    rows = plan(&rows, &live, T1).rows;
    assert_eq!(class_in(&rows, "events", "kind"), DataClass::Personal);
    confirm_row(
        &mut rows,
        &cref("public", "events", "kind"),
        DataClass::Normal,
    );
    assert_eq!(class_in(&rows, "events_2027_01", "kind"), DataClass::Normal);
    assert_eq!(class_in(&rows, "events", "kind"), DataClass::Normal);
    // A person can make a partition stricter: the levels above follow, a sibling does not.
    confirm_row(
        &mut rows,
        &cref("public", "events_2027_01", "id"),
        DataClass::Secret,
    );
    assert_eq!(class_in(&rows, "events_2027", "id"), DataClass::Secret);
    assert_eq!(class_in(&rows, "events", "id"), DataClass::Secret);
}

/// A column that only the child has does not follow, and a table that moves to another parent
/// stops following.
#[test]
fn only_columns_of_the_parent_follow_and_a_move_ends_it() {
    let start = [
        pg_col("a", "x", 10, 1, 25),
        pg_col("b", "x", 11, 1, 25),
        child_col("c", "x", 20, 1, &[10]),
        child_col("c", "own", 20, 2, &[10]),
    ];
    let mut rows = plan(&[], &start, T0).rows;
    confirm_row(&mut rows, &cref("public", "a", "x"), DataClass::Normal);
    confirm_row(&mut rows, &cref("public", "b", "x"), DataClass::Normal);
    assert_eq!(class_in(&rows, "c", "x"), DataClass::Normal);
    assert_eq!(class_in(&rows, "c", "own"), DataClass::Personal);
    let moved = [
        start[0].clone(),
        start[1].clone(),
        child_col("c", "x", 20, 1, &[11]),
        child_col("c", "own", 20, 2, &[11]),
    ];
    let rows = plan(&rows, &moved, T1).rows;
    assert_eq!(class_in(&rows, "c", "x"), DataClass::Personal);
    assert_eq!(class_in(&rows, "b", "x"), DataClass::Personal);
    assert_eq!(class_in(&rows, "a", "x"), DataClass::Normal);
}

/// A rename of the parent's column goes to its partitions, which go on following. A partition whose
/// own columns got other names (detached and attached again in one migration) stops following:
/// its addresses would have the class of `label`.
#[test]
fn a_partition_follows_a_rename_of_the_parent_only() {
    let start = [
        pg_col("events", "email", 10, 1, 25),
        pg_col("events", "label", 10, 2, 25),
        child_col("events_1", "email", 20, 1, &[10]),
        child_col("events_1", "label", 20, 2, &[10]),
    ];
    let mut rows = plan(&[], &start, T0).rows;
    confirm_row(
        &mut rows,
        &cref("public", "events", "label"),
        DataClass::Normal,
    );
    assert_eq!(class_in(&rows, "events_1", "label"), DataClass::Normal);

    let swapped = [
        start[0].clone(),
        start[1].clone(),
        child_col("events_1", "label", 20, 1, &[10]),
        child_col("events_1", "email", 20, 2, &[10]),
    ];
    let p = plan(&rows, &swapped, T1);
    assert_eq!(class_in(&p.rows, "events_1", "label"), DataClass::Personal);
    assert_eq!(class_in(&p.rows, "events", "label"), DataClass::Personal);

    let renamed = [
        start[0].clone(),
        pg_col("events", "title", 10, 2, 25),
        start[2].clone(),
        child_col("events_1", "title", 20, 2, &[10]),
    ];
    let mut rows = plan(&rows, &renamed, T1).rows;
    assert_eq!(class_in(&rows, "events", "title"), DataClass::Personal);
    confirm_row(
        &mut rows,
        &cref("public", "events", "title"),
        DataClass::Normal,
    );
    assert_eq!(class_in(&rows, "events_1", "title"), DataClass::Normal);
    assert_eq!(class_in(&rows, "events", "title"), DataClass::Normal);
}

/// Kimi review of SQL-SAFE, second review, 2: a column that was dropped and made again in the child
/// alone (detached, or with a name that the parent has) never follows, whatever its confirmation
/// was. A drop and an add in the parent makes a new column in every partition, which follows.
#[test]
fn a_column_made_again_in_a_child_does_not_follow() {
    let start = [
        pg_col("p", "email", 10, 1, 25),
        pg_col("p", "mail", 10, 2, 25),
        child_col("c", "email", 20, 1, &[10]),
        child_col("c", "mail", 20, 2, &[10]),
    ];
    for confirmed in [None, Some(DataClass::Normal)] {
        let mut rows = plan(&[], &start, T0).rows;
        for c in ["email", "mail"] {
            confirm_row(&mut rows, &cref("public", "p", c), DataClass::Normal);
        }
        if let Some(class) = confirmed {
            confirm_row(&mut rows, &cref("public", "c", "email"), class);
        }
        assert_eq!(class_in(&rows, "p", "email"), DataClass::Normal);
        // `email` made again under its name, then `mail` in the place of a dropped column.
        let again = [
            start[0].clone(),
            start[1].clone(),
            child_col("c", "email", 20, 3, &[10]),
            start[3].clone(),
        ];
        let p = plan(&rows, &again, T1);
        assert!(!row(&p.rows, &cref("public", "c", "email")).follows_parent);
        assert_eq!(class_in(&p.rows, "c", "email"), DataClass::Personal);
        assert_eq!(class_in(&p.rows, "p", "email"), DataClass::Personal);
        assert_eq!(class_in(&p.rows, "p", "mail"), DataClass::Normal);
        let next = plan(&p.rows, &again, T2);
        assert!(!next.outcome.rows_changed, "{:?}", next.outcome);
        assert_eq!(class_in(&next.rows, "p", "email"), DataClass::Personal);

        // The parent made its column again: the new column of the child comes from there.
        let parent_too = [
            pg_col("p", "email", 10, 3, 25),
            start[1].clone(),
            child_col("c", "email", 20, 3, &[10]),
            start[3].clone(),
        ];
        let mut rows = plan(&rows, &parent_too, T1).rows;
        assert_eq!(class_in(&rows, "p", "email"), DataClass::Personal);
        confirm_row(&mut rows, &cref("public", "p", "email"), DataClass::Normal);
        assert_eq!(class_in(&rows, "p", "email"), DataClass::Normal);
    }
    // Under a name that the child never had: `own` goes and `mail` comes, which `p` has already.
    let before = [
        start[0].clone(),
        start[1].clone(),
        start[2].clone(),
        child_col("c", "own", 20, 2, &[10]),
    ];
    let mut rows = plan(&[], &before, T0).rows;
    confirm_row(&mut rows, &cref("public", "p", "mail"), DataClass::Normal);
    let after = [
        start[0].clone(),
        start[1].clone(),
        start[2].clone(),
        child_col("c", "mail", 20, 3, &[10]),
    ];
    let rows = plan(&rows, &after, T1).rows;
    assert_eq!(class_in(&rows, "c", "mail"), DataClass::Personal);
    assert_eq!(class_in(&rows, "p", "mail"), DataClass::Personal);
}

/// Review of SQL-SAFE, 2: a reset of a partition's column that a person had confirmed as `personal`
/// or `secret` waits for a person; a new confirmation of the parent alone does not show its values.
#[test]
fn a_reset_never_gives_a_stricter_column_the_class_of_its_parent() {
    let start = [
        pg_col("events", "note", 10, 1, 25),
        child_col("events_1", "note", 20, 1, &[10]),
    ];
    let retype = |l: &LiveColumn| {
        let mut l = l.clone();
        l.identity.as_mut().unwrap().type_oid = 1043;
        l.data_type = "character varying".into();
        l
    };
    let retyped = [retype(&start[0]), retype(&start[1])];
    // Dropped and added in the parent, so in the partition too.
    let again = [
        pg_col("events", "note", 10, 2, 25),
        child_col("events_1", "note", 20, 2, &[10]),
    ];
    // The partition made again under its name.
    let table_again = [
        start[0].clone(),
        child_col("events_1", "note", 30, 1, &[10]),
    ];
    for (what, after) in [
        ("retyped", &retyped),
        ("dropped and added", &again),
        ("a new table", &table_again),
    ] {
        for (class, follows) in [
            (DataClass::Normal, true),
            (DataClass::Personal, false),
            (DataClass::Secret, false),
        ] {
            let mut rows = plan(&[], &start, T0).rows;
            confirm_row(
                &mut rows,
                &cref("public", "events", "note"),
                DataClass::Normal,
            );
            confirm_row(&mut rows, &cref("public", "events_1", "note"), class);
            let mut rows = plan(&rows, after, T1).rows;
            confirm_row(
                &mut rows,
                &cref("public", "events", "note"),
                DataClass::Normal,
            );
            let want = if follows {
                DataClass::Normal
            } else {
                DataClass::Personal
            };
            for t in ["events", "events_1"] {
                assert_eq!(class_in(&rows, t, "note"), want, "{what}, {class:?}, {t}");
            }
        }
    }
}

/// A partition column whose class the manifest alone makes stricter, by what it says of the column:
/// taken back (no key) or `secret`; with the class of the store before it (Kimi re-check, 1).
fn stricter_manifests() -> Vec<(Option<DataClass>, HashMap<String, DataClass>)> {
    let parent = ("public.events.note".to_string(), DataClass::Normal);
    let secret = ("public.events_1.note".to_string(), DataClass::Secret);
    vec![
        (Some(DataClass::Normal), HashMap::from([parent.clone()])),
        (
            Some(DataClass::Normal),
            HashMap::from([parent.clone(), secret.clone()]),
        ),
        (None, HashMap::from([parent, secret])),
    ]
}

/// Kimi re-check of SQL-SAFE, 1: a reset does not follow either when only the manifest made the
/// column stricter, nor does the column of a copy; with equal classes, and for a column without a
/// class of its own, it does. On a store, so both keep the rule.
async fn manifest_resets_conform(store: &dyn ColumnStore, tenant: TenantId, node: NodeId) {
    let parent = |attnum| pg_col("events", "note", 10, attnum, 25);
    let child = |attnum| child_col("events_1", "note", 20, attnum, &[10]);
    let note = cref("public", "events_1", "note");
    let normal = |keys: &[&str]| -> HashMap<String, DataClass> {
        keys.iter()
            .map(|k| (format!("public.{k}.note"), DataClass::Normal))
            .collect()
    };
    let mut cases: Vec<_> = stricter_manifests()
        .into_iter()
        .map(|(confirmed, m)| (confirmed, m, false))
        .collect();
    cases.push((
        Some(DataClass::Normal),
        normal(&["events", "events_1"]),
        true,
    ));
    cases.push((None, normal(&["events"]), true));
    for (confirmed, manifest, follows) in cases {
        let mut rows = plan(&[], &[parent(1), child(1)], T0).rows;
        confirm_row(
            &mut rows,
            &cref("public", "events", "note"),
            DataClass::Normal,
        );
        if let Some(class) = confirmed {
            confirm_row(&mut rows, &note, class);
        }
        let m = Some(&manifest);
        let what = format!("{confirmed:?}, {manifest:?}");
        let live = [parent(2), child(2)];
        let reset = plan_with_manifest(&rows, m, &live, None, T1).rows;
        assert_eq!(row(&reset, &note).follows_parent, follows, "{what}");
        let copy = first_rows(&rows, m, &live, T1);
        assert_eq!(row(&copy, &note).follows_parent, follows, "{what}");
    }
    // The store hands the manifest on: a new partition, then a reset under a `secret` key.
    store.sync(tenant, node, &[], T0).await.unwrap();
    let born = [
        pg_col("log", "note", 50, 1, 25),
        child_col("log_1", "note", 60, 1, &[50]),
    ];
    let (rows, _) = store.sync(tenant, node, &born, T1).await.unwrap();
    let note = cref("public", "log_1", "note");
    assert!(row(&rows, &note).follows_parent);
    let manifest = HashMap::from([("public.log_1.note".to_string(), DataClass::Secret)]);
    let again = [
        pg_col("log", "note", 50, 2, 25),
        child_col("log_1", "note", 60, 2, &[50]),
    ];
    store
        .sync_with(tenant, node, Some(&manifest), &again, T2)
        .await
        .unwrap();
    let rows = store.list(tenant, node).await.unwrap();
    assert!(!row(&rows, &note).follows_parent);
}

/// Both stores persist the effective secret class while the new name awaits confirmation.
async fn secret_renames_conform(
    store: &dyn ColumnStore,
    tenant: TenantId,
    node: NodeId,
    user: UserId,
    version: VersionId,
) {
    for identified in [true, false] {
        let col = |table, name, attnum| {
            if identified {
                pg_col(table, name, 111, attnum, 25)
            } else {
                lite_col(table, name, "text")
            }
        };
        let old = col("labels", "label", 1);
        store
            .sync(tenant, node, std::slice::from_ref(&old), T0)
            .await
            .unwrap();
        let manifest = if identified {
            HashMap::from([(data_class_key(&old.column), DataClass::Secret)])
        } else {
            store
                .confirm(
                    &ctx(tenant, user),
                    node,
                    &[(old.column.clone(), DataClass::Secret)],
                    version,
                )
                .await
                .unwrap();
            HashMap::new()
        };
        let new = col("labels", "title", 1);
        let other = col("labels", "category", 2);
        store
            .sync_with(
                tenant,
                node,
                Some(&manifest),
                &[new.clone(), other.clone()],
                T1,
            )
            .await
            .unwrap();
        let rows = store.list(tenant, node).await.unwrap();
        assert_eq!(effective_class(row(&rows, &new.column)), DataClass::Secret);
        assert!(row(&rows, &new.column).confirmed.is_none());
        assert_eq!(
            effective_class(row(&rows, &other.column)),
            if identified {
                DataClass::Personal
            } else {
                DataClass::Secret
            }
        );
        let renamed = col("titles", "title", 1);
        store
            .sync(tenant, node, std::slice::from_ref(&renamed), T2)
            .await
            .unwrap();
        let rows = store.list(tenant, node).await.unwrap();
        assert_eq!(
            effective_class(row(&rows, &renamed.column)),
            DataClass::Secret
        );
        // Another sync, and another new column, do not end it.
        let later = col("titles", "later", 3);
        let live = [renamed.clone(), later.clone()];
        store.sync(tenant, node, &live, T2).await.unwrap();
        let rows = store.list(tenant, node).await.unwrap();
        assert_eq!(
            effective_class(row(&rows, &renamed.column)),
            DataClass::Secret
        );
        assert_eq!(
            effective_class(row(&rows, &later.column)),
            DataClass::Personal
        );
        // Nor does a table that was made again with the same names.
        if identified {
            let again = pg_col("titles", "title", 112, 1, 25);
            let live = [again, pg_col("titles", "later", 112, 3, 25)];
            store.sync(tenant, node, &live, T2).await.unwrap();
            let rows = store.list(tenant, node).await.unwrap();
            assert_eq!(
                effective_class(row(&rows, &renamed.column)),
                DataClass::Secret
            );
            assert_eq!(
                effective_class(row(&rows, &later.column)),
                DataClass::Personal
            );
            store
                .sync(tenant, node, &[renamed.clone(), later.clone()], T2)
                .await
                .unwrap();
        }
        // A person's class ends it once and for all: also over later syncs and the next rename.
        let normal = [(renamed.column.clone(), DataClass::Normal)];
        store
            .confirm(&ctx(tenant, user), node, &normal, version)
            .await
            .unwrap();
        store.sync(tenant, node, &live, T2).await.unwrap();
        let rows = store.list(tenant, node).await.unwrap();
        assert!(!row(&rows, &renamed.column).retained_secret);
        assert_eq!(
            effective_class(row(&rows, &renamed.column)),
            DataClass::Normal
        );
        let again = col("titles", "heading", 1);
        store
            .sync(tenant, node, &[again.clone(), later], T2)
            .await
            .unwrap();
        let rows = store.list(tenant, node).await.unwrap();
        assert_eq!(
            effective_class(row(&rows, &again.column)),
            DataClass::Personal
        );
        // A class that a person decided with the migration that renames holds from its sync on.
        let marked = [(again.column.clone(), DataClass::Secret)];
        store
            .confirm(&ctx(tenant, user), node, &marked, version)
            .await
            .unwrap();
        let moved = col("titles", "caption", 1);
        let decided = DecidedSecrets {
            columns: vec![(moved.column.clone(), user)],
            version,
        };
        let live = std::slice::from_ref(&moved);
        store
            .sync_change(
                tenant,
                node,
                None,
                live,
                RanChange {
                    decided: Some(&decided),
                    moves: None,
                },
                T2,
            )
            .await
            .unwrap();
        let rows = store.list(tenant, node).await.unwrap();
        let r = row(&rows, &moved.column);
        assert_eq!(effective_class(r), DataClass::Secret);
        assert!(r.confirmed.is_some() && !r.retained_secret);
        store.sync(tenant, node, &[], T2).await.unwrap();
    }
}

/// A partition that is `secret` only because it follows its parent follows it through a rename too, so
/// one confirmation of the parent ends both. A class of its own stays with it.
async fn renamed_partitions_conform(
    store: &dyn ColumnStore,
    tenant: TenantId,
    node: NodeId,
    user: UserId,
    version: VersionId,
) {
    let person = ctx(tenant, user);
    let class_of = |rows: &[ColumnRow], c: &ColumnRef| {
        let all = resolved_classes(rows, None);
        all.into_iter().find(|(x, _)| x == c).unwrap().1
    };
    // Both tables get another column name; only the partition gets another name; the partition has a
    // class of its own.
    for (rel, column, partition, own) in [
        (121, "title", "events_1", false),
        (123, "token", "events_old", false),
        (125, "title", "events_1", true),
    ] {
        let live = |column: &str, partition: &str| {
            [
                pg_col("events", column, rel, 1, 25),
                child_col(partition, column, rel + 1, 1, &[rel]),
            ]
        };
        let old = live("token", "events_1");
        store.sync(tenant, node, &old, T0).await.unwrap();
        let mut marked = vec![(old[0].column.clone(), DataClass::Secret)];
        if own {
            marked.push((old[1].column.clone(), DataClass::Secret));
        }
        store
            .confirm(&person, node, &marked, version)
            .await
            .unwrap();
        let new = live(column, partition);
        store.sync(tenant, node, &new, T1).await.unwrap();
        let rows = store.list(tenant, node).await.unwrap();
        for c in &new {
            assert_eq!(class_of(&rows, &c.column), DataClass::Secret, "{c:?}");
        }
        assert_eq!(row(&rows, &new[1].column).retained_secret, own);
        let normal = [(new[0].column.clone(), DataClass::Normal)];
        store
            .confirm(&person, node, &normal, version)
            .await
            .unwrap();
        store.sync(tenant, node, &new, T2).await.unwrap();
        let rows = store.list(tenant, node).await.unwrap();
        // The parent shows the rows of the partition, so it is as strict as that one.
        let want = if own {
            DataClass::Secret
        } else {
            DataClass::Normal
        };
        for c in &new {
            assert_eq!(class_of(&rows, &c.column), want, "{c:?}");
        }
        store.sync(tenant, node, &[], T2).await.unwrap();
    }
}

/// SQLite: the classes follow the names through the text of a change. `labels.title` is `secret`,
/// `labels.note` and `other.title` are `normal`. For each change: the columns that it leaves, and the
/// ones that are `secret` then.
#[test]
fn sqlite_renames_are_followed_through_the_text() {
    let cols = |names: &[&str]| -> Vec<LiveColumn> {
        let one = |n: &&str| {
            let (t, c) = n.split_once('.').unwrap();
            lite_col(t, c, "text")
        };
        names.iter().map(one).collect()
    };
    let old = cols(&["labels.title", "labels.note", "other.title"]);
    let mut rows = plan(&[], &old, T0).rows;
    confirm_row(&mut rows, &old[0].column, DataClass::Secret);
    confirm_row(&mut rows, &old[1].column, DataClass::Normal);
    confirm_row(&mut rows, &old[2].column, DataClass::Normal);
    let same = &["labels.title", "labels.note", "other.title"][..];
    for (up, left, secret) in [
        // The old name is used again.
        (
            "alter table labels rename column title to archived; alter table labels add column title text",
            &[
                "labels.archived",
                "labels.title",
                "labels.note",
                "other.title",
            ][..],
            &["labels.archived"][..],
        ),
        // Two columns swap their names, also with other letters and quotes.
        (
            "alter table labels rename column title to x; alter table labels rename column note to title; \
             alter table labels rename column x to note",
            same,
            &["labels.note"],
        ),
        (
            "ALTER TABLE LABELS RENAME \"Title\" TO X; alter table [labels] rename note to title; \
             alter table main.`labels` rename x to note",
            same,
            &["labels.note"],
        ),
        // Two tables swap their names.
        (
            "alter table labels rename to x; alter table other rename to labels; alter table x rename to other",
            &["other.title", "other.note", "labels.title"],
            &["other.title"],
        ),
        // The name of another column.
        (
            "alter table labels drop column note; alter table labels rename column title to note",
            &["labels.note", "other.title"],
            &["labels.note"],
        ),
        // A `secret` column goes away: all that the change made can have its values.
        (
            "create table x (archived text, title text, note text); \
             insert into x select title, null, note from labels; drop table labels; \
             alter table x rename to labels",
            &[
                "labels.archived",
                "labels.title",
                "labels.note",
                "other.title",
            ],
            &["labels.archived", "labels.title", "labels.note"],
        ),
        // Not followed: a statement that the parser does not know, and a temporary table.
        (
            "alter table labels rename column title to x; reindex",
            &["labels.x", "labels.note", "other.title"],
            &["labels.x", "labels.note", "other.title"],
        ),
        (
            "create temp table labels (a text); alter table labels rename to y",
            same,
            same,
        ),
        // Nothing moves.
        ("create index i on labels (note)", same, &["labels.title"]),
        (
            "drop table other; create table other (title text)",
            same,
            &["labels.title"],
        ),
    ] {
        let live = cols(left);
        let moves = NameMoves::of(up);
        let rows = plan_with_manifest(&rows, None, &live, moves.as_ref(), T1).rows;
        // A later sync has no text, and changes nothing.
        for rows in [&rows, &plan(&rows, &live, T2).rows] {
            let found: Vec<ColumnRef> = live
                .iter()
                .map(|l| l.column.clone())
                .filter(|c| effective_class(row(rows, c)) == DataClass::Secret)
                .collect();
            let want: Vec<ColumnRef> = cols(secret).into_iter().map(|l| l.column).collect();
            assert_eq!(found, want, "{up}");
        }
    }
    // Without a `secret` column nothing is hidden.
    let mut open = plan(&[], &old, T0).rows;
    confirm_row(&mut open, &old[1].column, DataClass::Normal);
    for (up, note) in [
        ("drop table other", DataClass::Normal),
        // Not followed: `note` can be another column.
        ("drop table other; reindex", DataClass::Personal),
    ] {
        let moves = NameMoves::of(up);
        let rows = plan_with_manifest(&open, None, &old, moves.as_ref(), T1).rows;
        assert_eq!(effective_class(row(&rows, &old[1].column)), note, "{up}");
        assert!(rows.iter().all(|r| !r.retained_secret));
    }
}

/// SQLite names the columns of a view after its query, so a change of a table can move them.
#[test]
fn sqlite_views_are_made_again_by_a_rename() {
    let view = |c: &str| LiveColumn {
        view: true,
        ..lite_col("shown", c, "text")
    };
    let table = |c: &str| lite_col("labels", c, "text");
    let old = [table("title"), table("note"), view("title"), view("note")];
    for secret in [true, false] {
        let mut rows = plan(&[], &old, T0).rows;
        for l in &old {
            let hidden = secret && l.column.column == "title";
            let class = if hidden {
                DataClass::Secret
            } else {
                DataClass::Normal
            };
            confirm_row(&mut rows, &l.column, class);
        }
        let after = |up: &str, live: &[LiveColumn], c: &LiveColumn| {
            let moves = NameMoves::of(up);
            let rows = plan_with_manifest(&rows, None, live, moves.as_ref(), T1).rows;
            effective_class(row(&rows, &c.column))
        };
        let unsure = if secret {
            DataClass::Secret
        } else {
            DataClass::Personal
        };
        let again = "alter table labels rename column title to archived; \
                     alter table labels add column title text";
        let live = [
            table("archived"),
            table("title"),
            table("note"),
            view("archived"),
            view("title"),
            view("note"),
        ];
        for c in &live[3..] {
            assert_eq!(after(again, &live, c), unsure, "{c:?}");
        }
        assert_eq!(after(again, &live, &table("note")), DataClass::Normal);
        let swap = "alter table labels rename column title to x; \
                    alter table labels rename column note to title; \
                    alter table labels rename column x to note";
        assert_eq!(after(swap, &old, &view("note")), unsure);
        // A new column: only a view that shows it can have other values under its names.
        let add = "alter table labels add column more text";
        let mut live = old.to_vec();
        live.push(table("more"));
        assert_eq!(after(add, &live, &view("note")), DataClass::Normal);
        live.push(view("more"));
        assert_eq!(after(add, &live, &view("note")), unsure);
        // Nothing that touches a name.
        let index = "create index i on labels (note)";
        assert_eq!(after(index, &old, &view("note")), DataClass::Normal);
    }
}

/// Both stores take the moves of a change in the transaction of the sync.
async fn sqlite_moves_conform(
    store: &dyn ColumnStore,
    tenant: TenantId,
    node: NodeId,
    user: UserId,
    version: VersionId,
) {
    let live = [
        lite_col("moves", "title", "text"),
        lite_col("moves", "note", "text"),
    ];
    store.sync(tenant, node, &live, T0).await.unwrap();
    let marked = [
        (live[0].column.clone(), DataClass::Secret),
        (live[1].column.clone(), DataClass::Normal),
    ];
    store
        .confirm(&ctx(tenant, user), node, &marked, version)
        .await
        .unwrap();
    let moves = NameMoves::of(
        "alter table moves rename column title to x; alter table moves rename column note to title; \
         alter table moves rename column x to note",
    );
    let change = RanChange {
        decided: None,
        moves: moves.as_ref(),
    };
    store
        .sync_change(tenant, node, None, &live, change, T1)
        .await
        .unwrap();
    let rows = store.list(tenant, node).await.unwrap();
    assert_eq!(
        effective_class(row(&rows, &live[0].column)),
        DataClass::Personal
    );
    assert_eq!(
        effective_class(row(&rows, &live[1].column)),
        DataClass::Secret
    );
    store.sync(tenant, node, &[], T2).await.unwrap();
}

/// Kimi re-check of SQL-SAFE, round 2: a class that a person writes in the manifest after a reset, or
/// while the sync of it runs, ends the following in the next sync, before the key goes. And a table
/// whose columns were all dropped is no new table.
#[test]
fn a_class_written_after_a_reset_ends_the_following() {
    let live = |attnum| {
        [
            pg_col("events", "note", 10, attnum, 25),
            child_col("events_1", "note", 20, attnum, &[10]),
        ]
    };
    let note = cref("public", "events_1", "note");
    let rows = plan(&[], &live(1), T0).rows;
    let reset = plan_with_manifest(&rows, Some(&HashMap::new()), &live(2), None, T1).rows;
    assert!(row(&reset, &note).follows_parent);
    for class in [DataClass::Personal, DataClass::Secret] {
        let key = data_class_key(&note);
        let head = json!({ key.as_str(): class_name(class) });
        let head = head.as_object().unwrap();
        assert!(
            stale_keys(head, &reset).is_empty(),
            "the next sync needs it"
        );
        let manifest = HashMap::from([(key.clone(), class)]);
        let mut next = plan_with_manifest(&reset, Some(&manifest), &live(2), None, T2).rows;
        assert!(!row(&next, &note).follows_parent);
        assert_eq!(stale_keys(head, &next), [key]);
        confirm_row(
            &mut next,
            &cref("public", "events", "note"),
            DataClass::Normal,
        );
        assert_eq!(class_in(&next, "events", "note"), DataClass::Personal);
    }
    let normal = json!({ "public.events_1.note": "normal" });
    assert_eq!(stale_keys(normal.as_object().unwrap(), &reset).len(), 1);

    let apart = [live(1)[0].clone(), pg_col("staff", "old", 30, 1, 25)];
    let rows = plan(&[], &apart, T0).rows;
    let rows = plan(&rows, &apart[..1], T1).rows;
    let attached = [apart[0].clone(), child_col("staff", "note", 30, 2, &[10])];
    let mut rows = plan(&rows, &attached, T2).rows;
    confirm_row(
        &mut rows,
        &cref("public", "events", "note"),
        DataClass::Normal,
    );
    assert_eq!(class_in(&rows, "events", "note"), DataClass::Personal);
}

/// Review of SQL-SAFE, 3: the first rows of a copy keep which columns follow; without the rows of a
/// source (a restore) nothing follows. A first sync alone would let an attached table follow.
#[test]
fn a_copy_keeps_its_marks_and_a_restore_starts_without_any() {
    let apart = [
        pg_col("directory", "email", 10, 1, 25),
        pg_col("people", "email", 20, 1, 25),
    ];
    let rows = plan(&[], &apart, T0).rows;
    let attached = [
        apart[0].clone(),
        child_col("people", "email", 20, 1, &[10]),
        child_col("branch_office", "email", 30, 1, &[10]),
        child_col("vip", "email", 40, 1, &[10]),
    ];
    let mut source = plan(&rows, &attached, T1).rows;
    confirm_row(
        &mut source,
        &cref("public", "people", "email"),
        DataClass::Secret,
    );
    confirm_row(
        &mut source,
        &cref("public", "vip", "email"),
        DataClass::Secret,
    );
    // The copy has other OIDs.
    let copied = [
        pg_col("directory", "email", 110, 1, 25),
        child_col("people", "email", 120, 1, &[110]),
        child_col("branch_office", "email", 130, 1, &[110]),
        child_col("vip", "email", 140, 1, &[110]),
    ];
    for (from, office) in [(&source[..], true), (&[][..], false)] {
        let rows = first_rows(from, None, &copied, T1);
        assert!(
            rows.iter()
                .all(|r| r.confirmed.is_none()
                    && r.unconfirmed_reason == Some(UnconfirmedReason::New))
        );
        for (t, follows) in [("people", false), ("vip", false), ("branch_office", office)] {
            assert_eq!(
                row(&rows, &cref("public", t, "email")).follows_parent,
                follows,
                "{t}"
            );
        }
        // Attached before the first sync: the table was there, so it does not follow.
        let mut later = copied.to_vec();
        later.push(child_col("orders", "email", 150, 1, &[110]));
        let mut alone = copied.to_vec();
        alone.push(pg_col("orders", "email", 150, 1, 25));
        let attached = plan(&first_rows(from, None, &alone, T1), &later, T2).rows;
        assert!(!row(&attached, &cref("public", "orders", "email")).follows_parent);
        // The first sync builds the lens again; the next one changes nothing.
        let synced = plan(&rows, &copied, T2);
        assert!(synced.outcome.classes_changed(), "{:?}", synced.outcome);
        assert!(synced.outcome.reset.is_empty(), "{:?}", synced.outcome);
        let next = plan(&synced.rows, &copied, T2);
        assert!(!next.outcome.rows_changed, "{:?}", next.outcome);
        assert_eq!(
            row(&synced.rows, &cref("public", "branch_office", "email")).follows_parent,
            office
        );
        let mut rows = synced.rows;
        confirm_row(
            &mut rows,
            &cref("public", "directory", "email"),
            DataClass::Normal,
        );
        for t in ["people", "vip", "directory"] {
            assert_eq!(class_in(&rows, t, "email"), DataClass::Personal, "{t}");
        }
    }
}

/// Review K-1, C-2: names the store cannot hold (over 63 characters, empty, a NUL) get no row.
#[test]
fn names_the_store_cannot_hold_get_no_row() {
    let long = "x".repeat(MAX_NAME_CHARS + 1);
    let edge = "y".repeat(MAX_NAME_CHARS);
    // 63 characters of two bytes each: Postgres counts characters, so it fits.
    let wide = "õ".repeat(MAX_NAME_CHARS);
    let wide_long = "õ".repeat(MAX_NAME_CHARS + 1);
    assert!(fits_store(&cref("public", "t", &edge)));
    assert!(fits_store(&cref("public", "t", &wide)));
    for bad in [
        cref("public", "t", &long),
        cref("public", &long, "a"),
        cref(&long, "t", "a"),
        cref("public", "t", &wide_long),
        cref("public", "t", ""),
        cref("main", "", "a"),
        cref("public", "t", "a\0b"),
    ] {
        assert!(!fits_store(&bad), "{bad:?}");
    }
    let live = [
        pg_col("t", "a", 10, 1, 25),
        pg_col("t", &long, 10, 2, 25),
        pg_col(&long, "b", 11, 1, 25),
        pg_col("t", &edge, 10, 3, 25),
        pg_col("t", &wide, 10, 4, 25),
        lite_col("v", "", "TEXT"),
    ];
    let p = plan(&[], &live, T0);
    let names: Vec<&str> = p.rows.iter().map(|r| r.column.column.as_str()).collect();
    assert_eq!(p.rows.len(), 3, "{names:?}");
    assert!(p.rows.iter().all(|r| fits_store(&r.column)));
    assert_eq!(p.outcome.new.len(), 3);
    // The lens names only the stored columns; it takes the others as personal.
    let lens = lens_spec(&p.rows);
    assert_eq!(
        lens.class_of(&cref("public", "t", &long)),
        DataClass::Personal
    );

    // A confirmed column renamed to a long name: its row counts as dropped, and the new name
    // has no row (no confirmed class follows it).
    let mut rows = plan(&[], &[pg_col("t", "a", 10, 1, 25)], T0).rows;
    confirm_row(&mut rows, &cref("public", "t", "a"), DataClass::Normal);
    let p = plan(&rows, &[pg_col("t", &long, 10, 1, 25)], T1);
    assert_eq!(p.outcome.dropped, vec![cref("public", "t", "a")]);
    assert!(p.outcome.new.is_empty());
    assert_eq!(p.rows.len(), 1);
    assert!(!p.rows[0].is_live());
    assert_eq!(
        lens_spec(&p.rows).class_of(&cref("public", "t", &long)),
        DataClass::Personal
    );
}

#[test]
fn stale_keys_are_reset_or_gone_columns() {
    let live = [pg_col("t", "a", 10, 1, 25), pg_col("t", "b", 10, 2, 25)];
    let mut rows = plan(&[], &live, T0).rows;
    confirm_row(&mut rows, &cref("public", "t", "a"), DataClass::Normal);
    let mut dc = Map::new();
    dc.insert("public.t.a".into(), json!("normal"));
    dc.insert("public.t.gone".into(), json!("normal"));
    // A person may name a new column (it stays); a column that is gone does not.
    dc.insert("public.t.b".into(), json!("normal"));
    assert_eq!(stale_keys(&dc, &rows), vec!["public.t.gone".to_string()]);
    let renamed = plan(&rows, &[pg_col("t", "c", 10, 1, 25), live[1].clone()], T1).rows;
    let mut stale = stale_keys(&dc, &renamed);
    stale.sort();
    assert_eq!(
        stale,
        vec!["public.t.a".to_string(), "public.t.gone".to_string()]
    );
    // Retyped: the key names a live column whose class was reset.
    let retyped = plan(&rows, &[pg_col("t", "a", 10, 1, 23), live[1].clone()], T1).rows;
    assert!(stale_keys(&dc, &retyped).contains(&"public.t.a".to_string()));
}

#[test]
fn keys_quote_dots_and_quotes() {
    assert_eq!(
        data_class_key(&cref("public", "plants", "name")),
        "public.plants.name"
    );
    assert_eq!(
        data_class_key(&cref("public", "a.b", "say \"hi\"")),
        "public.\"a.b\".\"say \"\"hi\"\"\""
    );
}

#[test]
fn the_rules_suggest_from_names() {
    let class = |n: &str| rule_suggestion(n, T0).map(|s| s.class);
    assert_eq!(class("email"), Some(DataClass::Personal));
    assert_eq!(class("contact_email"), Some(DataClass::Personal));
    assert_eq!(class("phone"), Some(DataClass::Personal));
    assert_eq!(class("password_hash"), Some(DataClass::Secret));
    assert_eq!(class("api_token"), Some(DataClass::Secret));
    assert_eq!(class("name"), Some(DataClass::Personal));
    assert_eq!(class("first_name"), Some(DataClass::Personal));
    assert_eq!(class("address"), Some(DataClass::Personal));
    assert_eq!(class("notes"), Some(DataClass::Personal));
    assert_eq!(class("latin_name"), None);
    assert_eq!(class("id"), None);
    let s = rule_suggestion("email", T0).unwrap();
    assert!(s.reason.starts_with("Suggested by Ruum"));
    assert!(s.reason.chars().count() <= 500);
}

#[test]
fn the_user_required_hint_holds_ids_only() {
    let (t, n) = (TenantId::new(), NodeId::new());
    let e = confirm_user_required("https://ruum.localhost/", t, n).to_api();
    assert_eq!(e.code, ErrorCode::UserRequired);
    assert_eq!(
        e.hint.as_deref(),
        Some(format!("https://ruum.localhost/t/{t}/databases/{n}/columns").as_str())
    );
}

// --------------------------------------------------------------------- store conformance

/// One store, one database `node` of `tenant` (with a `databases` row) and a person `user`;
/// `version` is a manifest version of the node; `other` is another tenant.
async fn store_conforms(
    store: &dyn ColumnStore,
    tenant: TenantId,
    node: NodeId,
    user: UserId,
    version: VersionId,
    other: TenantId,
) {
    let c = |n: &str| cref("public", "t", n);
    let (rows, o) = store
        .sync(
            tenant,
            node,
            &[pg_col("t", "a", 10, 1, 25), pg_col("t", "b", 10, 2, 25)],
            T0,
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(o.new.len(), 2);
    assert_eq!(store.list(tenant, node).await.unwrap(), rows);
    assert_eq!(store.unconfirmed_count(tenant, node).await.unwrap(), 2);
    // A second sync of the same catalog changes nothing.
    let (_, o) = store
        .sync(
            tenant,
            node,
            &[pg_col("t", "a", 10, 1, 25), pg_col("t", "b", 10, 2, 25)],
            T1,
        )
        .await
        .unwrap();
    assert!(!o.rows_changed);

    // Suggestions: the newest wins; a column that does not exist writes nothing.
    let agent = Actor {
        actor: PrincipalRef {
            kind: PrincipalKind::Agent,
            id: PrincipalId(uuid::Uuid::now_v7()),
        },
        on_behalf_of: Some(user),
    };
    store
        .suggest(
            tenant,
            node,
            &[(c("a"), DataClass::Secret, "first".into())],
            agent,
            T0,
        )
        .await
        .unwrap();
    store
        .suggest(
            tenant,
            node,
            &[(c("a"), DataClass::Normal, "botanical".into())],
            agent,
            T1,
        )
        .await
        .unwrap();
    let err = store
        .suggest(
            tenant,
            node,
            &[
                (c("b"), DataClass::Normal, "x".into()),
                (c("nope"), DataClass::Normal, "x".into()),
            ],
            agent,
            T1,
        )
        .await
        .unwrap_err();
    assert_eq!(err.to_api().code, ErrorCode::ValidationFailed);
    let rows = store.list(tenant, node).await.unwrap();
    let a = row(&rows, &c("a"));
    let s = a.suggestion.as_ref().unwrap();
    assert_eq!(
        (s.class, s.reason.as_str(), s.by),
        (DataClass::Normal, "botanical", agent)
    );
    assert_eq!(
        effective_class(a),
        DataClass::Personal,
        "a suggestion is not a class"
    );
    assert!(
        row(&rows, &c("b")).suggestion.is_none(),
        "nothing of a refused call"
    );

    // A confirmation: by the person, with the version, and a journal entry.
    let person = ctx(tenant, user);
    let (done, change) = store
        .confirm(&person, node, &[(c("a"), DataClass::Normal)], version)
        .await
        .unwrap();
    assert_eq!(
        done,
        vec![Confirmed {
            column: c("a"),
            class: DataClass::Normal,
            old_class: None,
        }]
    );
    assert!(change.seq.is_some());
    assert_eq!(change.actor, person.actor);
    let rows = store.list(tenant, node).await.unwrap();
    let a = row(&rows, &c("a"));
    let conf = a.confirmed.as_ref().unwrap();
    assert_eq!(
        (conf.class, conf.by, conf.version),
        (DataClass::Normal, user, version)
    );
    assert_eq!(a.unconfirmed_reason, None);
    assert_eq!(effective_class(a), DataClass::Normal);
    assert_eq!(store.unconfirmed_count(tenant, node).await.unwrap(), 1);
    let err = store
        .confirm(&person, node, &[(c("nope"), DataClass::Normal)], version)
        .await
        .unwrap_err();
    assert_eq!(err.to_api().code, ErrorCode::ValidationFailed);

    // A rename resets; a drop marks the row; a rename onto the dropped name takes the row.
    let (rows, o) = store
        .sync(
            tenant,
            node,
            &[pg_col("t", "c", 10, 1, 25), pg_col("t", "b", 10, 2, 25)],
            T1,
        )
        .await
        .unwrap();
    assert_eq!(o.reset.len(), 1);
    assert_eq!(o.reset[0].old_class, Some(DataClass::Normal));
    assert!(row(&rows, &c("c")).confirmed.is_none());
    assert_eq!(store.unconfirmed_count(tenant, node).await.unwrap(), 2);
    let (rows, o) = store
        .sync(tenant, node, &[pg_col("t", "c", 10, 1, 25)], T1)
        .await
        .unwrap();
    assert_eq!(o.dropped, vec![c("b")]);
    assert!(!row(&rows, &c("b")).is_live());
    assert_eq!(store.unconfirmed_count(tenant, node).await.unwrap(), 1);
    let (rows, _) = store
        .sync(tenant, node, &[pg_col("t", "b", 10, 1, 25)], T2)
        .await
        .unwrap();
    let b = row(&rows, &c("b"));
    assert!(b.is_live());
    assert_eq!(b.unconfirmed_reason, Some(UnconfirmedReason::Renamed));
    assert_eq!(store.list(tenant, node).await.unwrap(), rows);
    // A drop and add of the same name, in one sync and in two.
    let (rows, _) = store
        .sync(tenant, node, &[pg_col("t", "b", 10, 5, 25)], T2)
        .await
        .unwrap();
    assert_eq!(
        row(&rows, &c("b")).unconfirmed_reason,
        Some(UnconfirmedReason::Recreated)
    );

    // The scheduled sync finds the database; another tenant sees nothing.
    assert!(store.databases().await.unwrap().contains(&(tenant, node)));
    assert!(store.list(other, node).await.unwrap().is_empty());
    assert_eq!(store.unconfirmed_count(other, node).await.unwrap(), 0);
}

/// A store keeps the parents of a table and the mark of a column that follows them (SQL-3).
async fn parents_conform(store: &dyn ColumnStore, tenant: TenantId, node: NodeId) {
    let live = [
        pg_col("events", "id", 4_000_000_001, 1, 25),
        child_col("events_1", "id", 97, 1, &[4_000_000_001]),
    ];
    let (rows, _) = store.sync(tenant, node, &live, T0).await.unwrap();
    assert_eq!(store.list(tenant, node).await.unwrap(), rows);
    let child = row(&rows, &cref("public", "events_1", "id"));
    assert_eq!(child.parents, [4_000_000_001]);
    assert!(child.follows_parent);
    let (_, o) = store.sync(tenant, node, &live, T1).await.unwrap();
    assert!(!o.rows_changed, "{o:?}");
    let apart = [live[0].clone(), pg_col("events_1", "id", 97, 1, 25)];
    let (rows, o) = store.sync(tenant, node, &apart, T1).await.unwrap();
    assert!(o.parents_changed && o.classes_changed(), "{o:?}");
    let child = row(&rows, &cref("public", "events_1", "id"));
    assert!(child.parents.is_empty() && !child.follows_parent);
    assert_eq!(store.list(tenant, node).await.unwrap(), rows);
    // A new child follows; its column made again in the child alone does not (Kimi review).
    let born = [
        live[0].clone(),
        child_col("events_2", "id", 98, 1, &[4_000_000_001]),
    ];
    let (rows, _) = store.sync(tenant, node, &born, T1).await.unwrap();
    assert!(row(&rows, &cref("public", "events_2", "id")).follows_parent);
    let again = [
        live[0].clone(),
        child_col("events_2", "id", 98, 2, &[4_000_000_001]),
    ];
    store.sync(tenant, node, &again, T2).await.unwrap();
    let rows = store.list(tenant, node).await.unwrap();
    assert!(!row(&rows, &cref("public", "events_2", "id")).follows_parent);
}

/// Review K-1, C-2: a sync with names that `database_columns` cannot hold (over 63 characters,
/// empty) succeeds on every store, writes no row for them and keeps the other columns. The
/// live set replaces every earlier column of the database.
/// A store keeps the definition hash of a computed column (review-Q-2-1 F-1).
async fn definitions_conform(
    store: &dyn ColumnStore,
    tenant: TenantId,
    node: NodeId,
    user: UserId,
    version: VersionId,
) {
    let live = [computed_col("defs", "n", 95, 1, -42)];
    let (rows, _) = store.sync(tenant, node, &live, T0).await.unwrap();
    assert_eq!(store.list(tenant, node).await.unwrap(), rows);
    let stored = row(&rows, &cref("public", "defs", "n"));
    assert_eq!(stored.identity.and_then(|i| i.definition), Some(-42));
    let (_, o) = store.sync(tenant, node, &live, T1).await.unwrap();
    assert!(!o.rows_changed, "{o:?}");
    let (rows, o) = store
        .sync(tenant, node, &[computed_col("defs", "n", 95, 1, 43)], T1)
        .await
        .unwrap();
    assert_eq!(o.reset.len(), 1, "{o:?}");
    assert_eq!(
        row(&rows, &cref("public", "defs", "n")).unconfirmed_reason,
        Some(UnconfirmedReason::Redefined)
    );
    assert_eq!(store.list(tenant, node).await.unwrap(), rows);

    // Backlog D2-4: the sync of a migration stores the decided `secret` of a new or reset column,
    // and leaves a column alone that was there. Backlog S-20: it holds over a new definition.
    let n = cref("public", "defs", "n");
    let made = cref("public", "defs", "made");
    let live = |definition| {
        [
            computed_col("defs", "n", 95, 1, 43),
            computed_col("defs", "made", 95, 2, definition),
        ]
    };
    let decided = DecidedSecrets {
        columns: vec![(n.clone(), user), (made.clone(), user)],
        version,
    };
    let (_, o) = store
        .sync_change(
            tenant,
            node,
            None,
            &live(1),
            RanChange {
                decided: Some(&decided),
                moves: None,
            },
            T1,
        )
        .await
        .unwrap();
    assert_eq!(o.new, vec![made.clone()]);
    let rows = store.list(tenant, node).await.unwrap();
    assert_eq!(effective_class(row(&rows, &n)), DataClass::Personal);
    assert_eq!(
        row(&rows, &made).confirmed,
        Some(Confirmation {
            class: DataClass::Secret,
            by: user,
            at: T1,
            version,
        })
    );
    // `n` has no confirmation, and only the manifest says `secret`: a reset would delete the key.
    let manifest = HashMap::from([(data_class_key(&n), DataClass::Secret)]);
    let mut changed = live(2);
    changed[0].identity.as_mut().unwrap().definition = Some(44);
    let (_, o) = store
        .sync_with(tenant, node, Some(&manifest), &changed, T2)
        .await
        .unwrap();
    assert!(o.reset.is_empty(), "{o:?}");
    let rows = store.list(tenant, node).await.unwrap();
    assert_eq!(effective_class(row(&rows, &made)), DataClass::Secret);
    let stored = row(&rows, &n);
    assert_eq!(stored.identity.and_then(|i| i.definition), Some(44));
}

async fn unfit_names_conform(store: &dyn ColumnStore, tenant: TenantId, node: NodeId) {
    let long = "c".repeat(MAX_NAME_CHARS + 14);
    let edge = "e".repeat(MAX_NAME_CHARS);
    let wide = "ä".repeat(MAX_NAME_CHARS);
    let live = [
        pg_col("long_names", "a", 90, 1, 25),
        pg_col("long_names", &long, 90, 2, 25),
        pg_col(&long, "b", 91, 1, 25),
        pg_col("long_names", "", 90, 3, 25),
        pg_col("long_names", &edge, 90, 4, 25),
        pg_col("long_names", &wide, 90, 5, 25),
    ];
    let (rows, o) = store.sync(tenant, node, &live, T0).await.unwrap();
    assert!(rows.iter().all(|r| fits_store(&r.column)), "{rows:#?}");
    let mut new = o.new.clone();
    new.sort();
    let mut want = vec![
        cref("public", "long_names", "a"),
        cref("public", "long_names", &edge),
        cref("public", "long_names", &wide),
    ];
    want.sort();
    assert_eq!(new, want);
    assert_eq!(store.list(tenant, node).await.unwrap(), rows);
    // Only the three stored columns are live (an earlier table's columns count as dropped).
    assert_eq!(store.unconfirmed_count(tenant, node).await.unwrap(), 3);
    // The same catalog again changes nothing.
    let (_, o) = store.sync(tenant, node, &live, T1).await.unwrap();
    assert!(!o.rows_changed, "{o:?}");
    // A suggestion for a long name finds no column.
    assert!(
        store
            .suggest(
                tenant,
                node,
                &[(
                    cref("public", "long_names", &long),
                    DataClass::Normal,
                    "x".into()
                )],
                system_actor(),
                T1,
            )
            .await
            .is_err()
    );
}

/// The in-memory services with a recording [`MaskingRules`], and an SQLite database made by
/// Alice that is ready.
async fn memory_world() -> (World, Arc<RecordingMaskingRules>, NodeId) {
    let mut w = world().await;
    let rec = Arc::new(RecordingMaskingRules::new());
    let d = w.s.databases.deps().clone();
    let keys = w.s.tenant_keys.clone();
    install(
        &mut w.s,
        DatabaseParts {
            engines: d.engines.clone(),
            keys: keys.clone(),
            store: d.store.clone(),
            typed: d.typed.clone(),
            columns: d.columns.clone(),
            masking: rec.clone(),
            grants: d.grants.clone(),
            queries: d.queries.log.clone(),
        },
    )
    .unwrap();
    let a = ctx(w.team.id, w.alice);
    let id =
        w.s.databases
            .create(
                &a,
                CreateDatabase {
                    parent_id: w.folder,
                    name: "Garden".into(),
                    manifest: json!({ "engine": "sqlite", "version": "3", "plan": "shared-small" }),
                    source: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
    assert_eq!(
        settled(&w.s, &a, id).await.status.state,
        ProviderState::Ready
    );
    (w, rec, id)
}

/// Runs statements as the owner kind through the engine of the services.
async fn run_sql(s: &Services, tenant: TenantId, id: NodeId, sqls: &[&str]) {
    let row = s
        .databases
        .deps()
        .store
        .get(tenant, id)
        .await
        .unwrap()
        .unwrap();
    let engine = s.database_engines.get(row.engine).unwrap().clone();
    let key = s
        .tenant_keys
        .engine_key(tenant, row.key_node_id)
        .await
        .unwrap();
    let role = RoleRef::new(row.database_ref(), RoleKind::Owner).unwrap();
    for sql in sqls {
        engine
            .execute(
                &role,
                &key,
                &StatementRequest {
                    sql: (*sql).into(),
                    params: vec![],
                    mode: StatementMode::Write,
                    timeout: Duration::from_secs(30),
                    max_rows: 10,
                    max_bytes: None,
                },
            )
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn memory_store_conforms() {
    let (w, _, id) = memory_world().await;
    let other = TenantId::new();
    let row =
        w.s.databases
            .deps()
            .typed
            .get(w.team.id, id)
            .await
            .unwrap()
            .unwrap();
    store_conforms(
        &*w.s.databases.deps().columns,
        w.team.id,
        id,
        w.alice,
        row.desired_version,
        other,
    )
    .await;
    unfit_names_conform(&*w.s.databases.deps().columns, w.team.id, id).await;
    definitions_conform(
        &*w.s.databases.deps().columns,
        w.team.id,
        id,
        w.alice,
        row.desired_version,
    )
    .await;
    parents_conform(&*w.s.databases.deps().columns, w.team.id, id).await;
    manifest_resets_conform(&*w.s.databases.deps().columns, w.team.id, id).await;
    secret_renames_conform(
        &*w.s.databases.deps().columns,
        w.team.id,
        id,
        w.alice,
        row.desired_version,
    )
    .await;
    renamed_partitions_conform(
        &*w.s.databases.deps().columns,
        w.team.id,
        id,
        w.alice,
        row.desired_version,
    )
    .await;
    sqlite_moves_conform(
        &*w.s.databases.deps().columns,
        w.team.id,
        id,
        w.alice,
        row.desired_version,
    )
    .await;
}

// ------------------------------------------------------------------------ the service

async fn head_classes(s: &Services, tenant: TenantId, id: NodeId) -> Map<String, Value> {
    let d = s.databases.deps();
    let row = d.typed.get(tenant, id).await.unwrap().unwrap();
    let m = d
        .store
        .manifest(tenant, row.desired_version)
        .await
        .unwrap()
        .unwrap();
    m["data_classes"].as_object().cloned().unwrap_or_default()
}

async fn agent_of(w: &World, user: UserId, max_role: Role) -> Context {
    use crate::agents::{AgentScope, Budget, NewAgent};
    let agent =
        w.s.agents
            .register(
                &ctx(w.team.id, user),
                NewAgent {
                    name: format!("agent {}", uuid::Uuid::now_v7().simple()),
                    description: None,
                    scope: AgentScope {
                        subtree: None,
                        max_role,
                        expires_at: None,
                        budget: Budget::default(),
                    },
                },
            )
            .await
            .unwrap();
    Context {
        tenant: w.team.id,
        actor: Actor {
            actor: PrincipalRef {
                kind: PrincipalKind::Agent,
                id: agent.id.into(),
            },
            on_behalf_of: Some(user),
        },
        scope: Some(agent.scope.as_scope()),
        idempotency_key: None,
    }
}

fn code<T>(r: Result<T>) -> (u16, String, String) {
    match r {
        Ok(_) => (200, String::new(), String::new()),
        Err(e) => {
            let a = e.to_api();
            (
                e.http_status(),
                serde_json::to_value(a.code)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default(),
                a.hint.unwrap_or_default(),
            )
        }
    }
}

#[tokio::test]
async fn list_suggest_confirm_and_reset() {
    let (w, rec, id) = memory_world().await;
    let (t, a) = (w.team.id, ctx(w.team.id, w.alice));
    run_sql(
        &w.s,
        t,
        id,
        &["create table plants (id integer primary key, latin_name text not null, email text)"],
    )
    .await;
    let s = &w.s.databases;

    // On demand: the list syncs; every column is personal and unconfirmed.
    let page = s
        .list_columns(&a, id, false, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 3);
    assert!(
        page.items
            .iter()
            .all(|c| c.data_class == DataClass::Personal)
    );
    assert!(page.items.iter().all(|c| c.confirmed_class.is_none()));
    let email = page.items.iter().find(|c| c.column == "email").unwrap();
    assert_eq!(email.suggestion.as_ref().unwrap().by, system_actor());
    assert_eq!(rec.take().len(), 1, "new columns change the classes");
    assert_eq!(s.get(&a, id).await.unwrap().unconfirmed_columns, 3);
    // Paging.
    let first = s
        .list_columns(
            &a,
            id,
            false,
            PageRequest {
                cursor: None,
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(first.items.len(), 2);
    let second = s
        .list_columns(
            &a,
            id,
            false,
            PageRequest {
                cursor: first.next_cursor.clone(),
                limit: Some(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert!(second.next_cursor.is_none());
    assert!(
        rec.take().is_empty(),
        "a sync without a change calls nothing"
    );

    // Suggestions: Bob (edit) and an agent with edit; a viewer agent may not.
    let audit = crate::audit::memory::MemoryAuditLog::default();
    let bob = ctx(t, w.bob);
    let suggest = |class: DataClass| SuggestRequest {
        suggestions: vec![SuggestItem {
            schema: "main".into(),
            table: "plants".into(),
            column: "latin_name".into(),
            class,
            reason: "botanical names".into(),
        }],
    };
    let items = s
        .suggest_columns(&bob, &audit, id, suggest(DataClass::Secret))
        .await
        .unwrap();
    assert_eq!(
        items[0].suggestion.as_ref().unwrap().class,
        DataClass::Secret
    );
    let editor_agent = agent_of(&w, w.alice, Role::Edit).await;
    let items = s
        .suggest_columns(&editor_agent, &audit, id, suggest(DataClass::Normal))
        .await
        .unwrap();
    let sug = items[0].suggestion.as_ref().unwrap();
    assert_eq!(sug.class, DataClass::Normal);
    assert_eq!(sug.by, editor_agent.actor);
    assert_eq!(items[0].data_class, DataClass::Personal, "still personal");
    let viewer_agent = agent_of(&w, w.alice, Role::View).await;
    assert_eq!(
        code(
            s.suggest_columns(&viewer_agent, &audit, id, suggest(DataClass::Normal))
                .await
        )
        .0,
        403
    );
    let mut bad = suggest(DataClass::Normal);
    bad.suggestions[0].column = "nope".into();
    assert_eq!(code(s.suggest_columns(&bob, &audit, id, bad).await).0, 422);
    let entries = audit
        .list(&a, crate::audit::AuditQuery::default())
        .await
        .unwrap()
        .items;
    assert_eq!(
        entries
            .iter()
            .filter(|e| e.action == "database.columns_suggested")
            .count(),
        2
    );
    assert!(
        rec.take().is_empty(),
        "a suggestion is no change of classes"
    );

    // Only a person with manage confirms.
    let confirm = |class: DataClass| ConfirmRequest {
        columns: vec![ConfirmItem {
            schema: "main".into(),
            table: "plants".into(),
            column: "latin_name".into(),
            class,
        }],
    };
    let manager_agent = agent_of(&w, w.alice, Role::Manage).await;
    let (status, code_name, hint) = code(
        s.confirm_columns(
            &manager_agent,
            "https://ruum.localhost",
            id,
            confirm(DataClass::Normal),
            None,
        )
        .await,
    );
    assert_eq!((status, code_name.as_str()), (403, "user_required"));
    assert_eq!(
        hint,
        format!("https://ruum.localhost/t/{t}/databases/{id}/columns")
    );
    assert_eq!(
        code(
            s.confirm_columns(
                &bob,
                "https://ruum.localhost",
                id,
                confirm(DataClass::Normal),
                None
            )
            .await
        )
        .0,
        403
    );
    assert!(rec.take().is_empty());
    let before = s.get(&a, id).await.unwrap().manifest_version_id;
    let w1 = s
        .confirm_columns(
            &a,
            "https://ruum.localhost",
            id,
            confirm(DataClass::Normal),
            None,
        )
        .await
        .unwrap();
    assert_ne!(
        w1.value.manifest_version_id, before,
        "a new manifest version"
    );
    assert_eq!(
        w1.value.manifest["data_classes"]["main.plants.latin_name"],
        "normal"
    );
    assert_eq!(w1.value.unconfirmed_columns, 2);
    assert_eq!(
        w1.value.status.state,
        ProviderState::Ready,
        "the version is applied"
    );
    assert_eq!(rec.take().len(), 1, "a confirmation calls classes_changed");
    let cols = s
        .list_columns(&a, id, false, PageRequest::default())
        .await
        .unwrap();
    let latin = cols
        .items
        .iter()
        .find(|c| c.column == "latin_name")
        .unwrap();
    assert_eq!(
        (latin.data_class, latin.confirmed_class, latin.confirmed_by),
        (DataClass::Normal, Some(DataClass::Normal), Some(w.alice))
    );
    assert_eq!(latin.confirmed_by_display_name.as_deref(), Some("alice"));
    let only = s
        .list_columns(&a, id, true, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(only.items.len(), 2);
    assert!(only.items.iter().all(|c| c.column != "latin_name"));
    let journal = w.handles.journal.entries(t);
    let e = journal
        .iter()
        .rev()
        .find(|e| e.event == EventType::DatabaseColumnsConfirmed)
        .expect("database.columns_confirmed");
    assert_eq!(e.node_id, Some(id));
    assert_eq!(e.data["version_id"], json!(w1.value.manifest_version_id));
    assert_eq!(e.data["columns"][0]["class"], "normal");
    assert_eq!(e.data["columns"][0]["old_class"], Value::Null);
    // Wave decision 2: the head manifest holds the confirmed classes.
    assert_eq!(head_classes(&w.s, t, id).await.len(), 1);

    // A rename (SQLite: by name) resets the column; the manifest loses the key, by the system.
    run_sql(
        &w.s,
        t,
        id,
        &["alter table plants rename column latin_name to botanical_name"],
    )
    .await;
    let n = s.sync_columns(t, id).await.unwrap();
    assert!(n.classes_changed());
    assert_eq!(rec.take().len(), 1, "a reset calls classes_changed");
    let rows = w.s.databases.deps().columns.list(t, id).await.unwrap();
    assert!(
        rows.iter()
            .filter(|r| r.is_live())
            .all(|r| r.confirmed.is_none())
    );
    assert!(
        head_classes(&w.s, t, id).await.is_empty(),
        "the key is gone"
    );
    let versions = s
        .list_versions(
            &a,
            id,
            crate::versions::VersionFilter::default(),
            PageRequest::default(),
        )
        .await
        .unwrap();
    assert_eq!(versions.items[0].actor, system_actor());
    assert_eq!(
        s.get(&a, id).await.unwrap().status.state,
        ProviderState::Ready
    );
}

/// Review K-1, C-2 (the probe's case): an unaliased expression column of a SQLite view is named
/// after the expression text, over 63 characters. The sync goes on, the column gets no row and
/// counts as personal; the other columns are listed as usual.
#[tokio::test]
async fn a_long_sqlite_view_column_counts_as_personal() {
    let (w, _, id) = memory_world().await;
    let (t, a) = (w.team.id, ctx(w.team.id, w.alice));
    run_sql(
        &w.s,
        t,
        id,
        &[
            "create table plants (id integer primary key, latin_name text, common_name text)",
            "create view v as select upper(latin_name) || ' (' || lower(common_name) || ') ' \
             || coalesce(common_name, 'unknown') from plants",
        ],
    )
    .await;
    let s = &w.s.databases;
    let outcome = s.sync_columns(t, id).await.unwrap();
    assert_eq!(outcome.new.len(), 3, "{outcome:?}");
    let page = s
        .list_columns(&a, id, false, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 3);
    assert!(page.items.iter().all(|c| c.table == "plants"));
    // The engine catalog has the long name; the store has no row of the view.
    let db = s.deps().store.get(t, id).await.unwrap().unwrap();
    let engine = w.s.database_engines.get(db.engine).unwrap().clone();
    let catalog = engine.catalog(&db.database_ref()).await.unwrap();
    let long: Vec<ColumnRef> = live_columns(&catalog, "main")
        .into_iter()
        .map(|l| l.column)
        .filter(|c| c.table == "v")
        .collect();
    assert_eq!(long.len(), 1, "{long:?}");
    assert!(long[0].column.chars().count() > MAX_NAME_CHARS, "{long:?}");
    let rows = s.deps().columns.list(t, id).await.unwrap();
    assert!(rows.iter().all(|r| r.column.table != "v"), "{rows:#?}");
    assert_eq!(lens_spec(&rows).class_of(&long[0]), DataClass::Personal);
    assert_eq!(s.unconfirmed_columns(t, id).await.unwrap(), 3);
}

#[tokio::test]
async fn the_scheduled_sync_reaches_every_database() {
    let (w, rec, id) = memory_world().await;
    run_sql(&w.s, w.team.id, id, &["create table t (a text)"]).await;
    // The memory store knows a database once it synced it.
    w.s.databases.sync_columns(w.team.id, id).await.unwrap();
    rec.take();
    run_sql(&w.s, w.team.id, id, &["create table u (b text)"]).await;
    assert_eq!(w.s.databases.sync_all_columns().await.unwrap(), 1);
    assert_eq!(rec.take().len(), 1);
    assert_eq!(
        w.s.databases
            .unconfirmed_columns(w.team.id, id)
            .await
            .unwrap(),
        2
    );
}

/// Card MAIL-1, DATABASES-2: a sync reads and writes under the migration lock, which a restore
/// holds, so a catalog from before a restore never clears the classes that the restore kept.
#[tokio::test]
async fn a_sync_leaves_a_database_alone_while_a_restore_holds_it() {
    let (w, _rec, id) = memory_world().await;
    let db = &w.s.databases;
    run_sql(&w.s, w.team.id, id, &["create table t (a text)"]).await;
    db.sync_columns(w.team.id, id).await.unwrap();
    let lock = db
        .deps()
        .store
        .lock_migrations(w.team.id, id, Duration::from_secs(1))
        .await
        .unwrap();
    run_sql(&w.s, w.team.id, id, &["create table u (b text)"]).await;
    let e = db.sync_columns(w.team.id, id).await.unwrap_err();
    assert_eq!(e.to_api().code.http_status(), 503);
    let columns = &db.deps().columns;
    assert_eq!(columns.list(w.team.id, id).await.unwrap().len(), 1);
    drop(lock);
    db.sync_columns(w.team.id, id).await.unwrap();
    assert_eq!(columns.list(w.team.id, id).await.unwrap().len(), 2);
}

// ------------------------------------------------------------------------ Postgres store

/// A tenant with a user, a root folder, a database node with its first manifest version and
/// its `databases` row, written as the system. Returns (tenant, node, user, version).
async fn seed_pg(pool: &sqlx::PgPool) -> (TenantId, NodeId, UserId, VersionId) {
    let (t, u, root, node, v) = (
        TenantId::new(),
        UserId::new(),
        NodeId::new(),
        NodeId::new(),
        VersionId::new(),
    );
    let manifest = json!({ "engine": "postgres", "version": "17", "plan": "shared-small" });
    let (bytes, hash) = crate::nodes::typed_manifest_bytes(&manifest);
    let mut tx = pool.begin().await.unwrap();
    for sql in [
        "set local ruum.system = 'on'",
        "set constraints all deferred",
    ] {
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
    }
    sqlx::query(
        "insert into tenants (id, name, kind, plan, root_node_id, created_kind, created_by) \
         values ($1, 't', 'team', 'team', $2, 'user', $3)",
    )
    .bind(t)
    .bind(root)
    .bind(u.0)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "insert into users (id, tenant_id, email, email_verified, display_name) \
         values ($1, $2, $3, true, 'x')",
    )
    .bind(u.0)
    .bind(t)
    .bind(format!("{}@example.test", u.0))
    .execute(&mut *tx)
    .await
    .unwrap();
    for (id, parent, kind, ty, head) in [
        (root, None, "folder", None, None),
        (node, Some(root), "typed", Some(NODE_TYPE), Some(v)),
    ] {
        sqlx::query(
            "insert into nodes (id, tenant_id, parent_id, name, kind, type, head_version, \
             owner_id, created_kind, created_by, updated_kind, updated_by) \
             values ($1, $2, $3, $4, $5::node_kind, $6, $7, $8, 'user', $8, 'user', $8)",
        )
        .bind(id)
        .bind(t)
        .bind(parent)
        .bind(id.to_string())
        .bind(kind)
        .bind(ty)
        .bind(head)
        .bind(u.0)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    sqlx::query(
        "insert into versions (id, tenant_id, node_id, manifest, encoding, size_bytes, \
         content_hash, actor_kind, actor) values ($1, $2, $3, $4, 'typed_manifest_v1', $5, $6, \
         'user', $7)",
    )
    .bind(v)
    .bind(t)
    .bind(node)
    .bind(&bytes)
    .bind(bytes.len() as i64)
    .bind(hash.to_vec())
    .bind(u.0)
    .execute(&mut *tx)
    .await
    .unwrap();
    crate::providers::postgres::insert_typed_node(
        &mut tx,
        &crate::providers::store::NewTypedNode {
            tenant_id: t,
            node_id: node,
            provider: PROVIDER_ID.into(),
            type_name: NODE_TYPE.into(),
            desired_version: v,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let store = crate::databases::PgDatabaseStore::new(pool.clone());
    crate::databases::DatabaseStore::insert(
        &store,
        &crate::databases::DatabaseRow {
            tenant_id: t,
            node_id: node,
            engine: EngineKind::Postgres,
            engine_version: "17".into(),
            cluster: "memory".into(),
            engine_name: format!("d_{}", &uuid::Uuid::now_v7().simple().to_string()[16..]),
            branch_of: None,
            branch_data: None,
            key_node_id: None,
            extensions: Vec::new(),
            size_bytes: 0,
        },
        &[],
    )
    .await
    .unwrap();
    (t, node, u, v)
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_store_conforms(pool: sqlx::PgPool) {
    let store = postgres::PgColumnStore::new(pool.clone());
    let (t, node, user, v) = seed_pg(&pool).await;
    let (other, _, _, _) = seed_pg(&pool).await;
    store_conforms(&store, t, node, user, v, other).await;
    // Review K-1, C-2: this failed on the check constraint of `database_columns` before.
    let (ft, fnode, _, _) = seed_pg(&pool).await;
    unfit_names_conform(&store, ft, fnode).await;
    let (dt, dnode, duser, dv) = seed_pg(&pool).await;
    definitions_conform(&store, dt, dnode, duser, dv).await;
    let (pt, pnode, person, version) = seed_pg(&pool).await;
    parents_conform(&store, pt, pnode).await;
    manifest_resets_conform(&store, pt, pnode).await;
    secret_renames_conform(&store, pt, pnode, person, version).await;
    renamed_partitions_conform(&store, pt, pnode, person, version).await;
    sqlite_moves_conform(&store, pt, pnode, person, version).await;
    // The journal entry is in the tenant's journal, with the envelope's type.
    let mut tx = crate::journal::postgres::begin_tenant(&pool, t)
        .await
        .unwrap();
    let data: Value = sqlx::query_scalar(
        "select data from journal where tenant_id = $1 and node_id = $2 \
         and type = 'database.columns_confirmed'",
    )
    .bind(t)
    .bind(node)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(data["columns"][0]["column"], "a");
    assert_eq!(data["approval_id"], Value::Null);

    let approval_id = uuid::Uuid::now_v7();
    let live = store.list(t, node).await.unwrap();
    let col = live.iter().find(|r| r.is_live()).unwrap().column.clone();
    let (_, change) = store
        .confirm_with_approval(
            &ctx(t, user),
            node,
            &[(col, DataClass::Secret)],
            v,
            Some(approval_id),
        )
        .await
        .unwrap();
    let mut tx = crate::journal::postgres::begin_tenant(&pool, t)
        .await
        .unwrap();
    let data: Value = sqlx::query_scalar(
        "select data from journal where tenant_id = $1 and node_id = $2 and seq = $3",
    )
    .bind(t)
    .bind(node)
    .bind(change.seq.unwrap())
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(data["approval_id"], json!(approval_id));
}

/// With row-level security off, only the tenant filters of the statements keep tenant B away
/// from A's rows (the mutation `databases-classes-tenant-filter-postgres` breaks one).
#[sqlx::test(migrations = "../../migrations")]
async fn postgres_store_filters_by_tenant_without_rls(pool: sqlx::PgPool) {
    for table in ["database_columns", "databases", "nodes", "journal"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "alter table {table} no force row level security"
        )))
        .execute(&pool)
        .await
        .unwrap();
    }
    let store = postgres::PgColumnStore::new(pool.clone());
    let (a, na, ua, va) = seed_pg(&pool).await;
    let (b, nb, _, _) = seed_pg(&pool).await;
    store
        .sync(a, na, &[pg_col("t", "x", 10, 1, 25)], T0)
        .await
        .unwrap();
    store
        .sync(b, nb, &[pg_col("t", "y", 10, 1, 25)], T0)
        .await
        .unwrap();
    assert!(store.list(b, na).await.unwrap().is_empty());
    assert_eq!(store.unconfirmed_count(b, na).await.unwrap(), 0);
    assert_eq!(store.list(a, na).await.unwrap().len(), 1);
    assert_eq!(store.unconfirmed_count(a, na).await.unwrap(), 1);
    assert_eq!(
        store.sync(b, na, &[], T1).await.unwrap_err().to_api().code,
        ErrorCode::NotFound
    );
    assert!(
        store
            .suggest(
                b,
                na,
                &[(cref("public", "t", "x"), DataClass::Normal, "r".into())],
                system_actor(),
                T1
            )
            .await
            .is_err()
    );
    assert!(
        store
            .confirm(
                &ctx(b, ua),
                na,
                &[(cref("public", "t", "x"), DataClass::Normal)],
                va
            )
            .await
            .is_err()
    );
    let rows = store.list(a, na).await.unwrap();
    assert!(rows[0].suggestion.is_none() && rows[0].confirmed.is_none());
    let mut all = store.databases().await.unwrap();
    all.sort();
    assert!(all.contains(&(a, na)) && all.contains(&(b, nb)));
}

// ------------------------------------------------------------------------ Postgres engine

/// The identity rules on the Postgres engine: each statement runs as a migration with the
/// [`ColumnSync`] of the database, as D-2 and Q-1 run it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_engine_resets_by_identity() {
    let required = std::env::var_os("CI").is_some()
        || std::env::var_os("RUUM_DBENGINE_REQUIRE_POSTGRES").is_some();
    let Some(config) = ruum_dbengine::postgres::PostgresConfig::from_env() else {
        assert!(
            !required,
            "RUUM_DBHOST_URL is not set: this test needs the data cluster"
        );
        eprintln!("skipped: RUUM_DBHOST_URL is not set");
        return;
    };
    let engine = match ruum_dbengine::postgres::PostgresEngine::connect(config).await {
        Ok(e) => Arc::new(e) as Arc<dyn DatabaseEngine>,
        Err(e) => {
            assert!(!required, "the data cluster: {e}");
            eprintln!("skipped: the data cluster does not answer: {e}");
            return;
        }
    };
    let mut w = world().await;
    let rec = Arc::new(RecordingMaskingRules::new());
    let d = w.s.databases.deps().clone();
    let keys = w.s.tenant_keys.clone();
    install(
        &mut w.s,
        DatabaseParts {
            engines: Engines {
                postgres: Some(engine.clone()),
                sqlite: None,
            },
            keys: keys.clone(),
            store: d.store.clone(),
            typed: d.typed.clone(),
            columns: d.columns.clone(),
            masking: rec.clone(),
            grants: d.grants.clone(),
            queries: d.queries.log.clone(),
        },
    )
    .unwrap();
    let (t, a) = (w.team.id, ctx(w.team.id, w.alice));
    let id =
        w.s.databases
            .create(
                &a,
                CreateDatabase {
                    parent_id: w.folder,
                    name: "Identity".into(),
                    manifest: json!({
                        "engine": "postgres", "version": "17", "plan": "shared-small",
                        "extensions": ["postgis"],
                    }),
                    source: None,
                    on_conflict: OnConflict::Fail,
                },
            )
            .await
            .unwrap()
            .value
            .node
            .id;
    assert_eq!(
        settled(&w.s, &a, id).await.status.state,
        ProviderState::Ready
    );
    let dbrow =
        w.s.databases
            .deps()
            .store
            .get(t, id)
            .await
            .unwrap()
            .unwrap();
    let key = w.s.tenant_keys.engine_key(t, None).await.unwrap();
    let s = w.s.databases.clone();
    let migrate = |up: &'static str| {
        let (s, engine, dbrow, key) = (s.clone(), engine.clone(), dbrow.clone(), key.clone());
        async move {
            let sync = s.column_sync(t, id, EngineKind::Postgres);
            engine
                .apply_migration(
                    &dbrow.database_ref(),
                    &key,
                    &MigrationRequest {
                        up: up.into(),
                        timeout: Duration::from_secs(30),
                        dry_run: false,
                    },
                    &sync,
                )
                .await
                .unwrap();
            sync.finish().await.unwrap();
        }
    };
    let confirm_all = |cols: &'static [&'static str]| {
        let (s, a) = (s.clone(), a.clone());
        async move {
            s.confirm_columns(
                &a,
                "https://ruum.localhost",
                id,
                ConfirmRequest {
                    columns: cols
                        .iter()
                        .map(|c| {
                            let (table, column) = c.split_once('.').unwrap();
                            ConfirmItem {
                                schema: "public".into(),
                                table: table.into(),
                                column: column.into(),
                                class: DataClass::Normal,
                            }
                        })
                        .collect(),
                },
                None,
            )
            .await
            .unwrap();
        }
    };
    let live = |s: DatabaseService| async move {
        let rows = s.deps.columns.list(t, id).await.unwrap();
        rows.into_iter().filter(|r| r.is_live()).collect::<Vec<_>>()
    };
    let get = |rows: &[ColumnRow], c: &str| {
        let (table, column) = c.split_once('.').unwrap();
        row(rows, &cref("public", table, column)).clone()
    };

    migrate("create table plants (id integer primary key, latin text, kind text, gone text, other text)").await;
    let rows = live((*s).clone()).await;
    assert_eq!(rows.len(), 5);
    assert!(rows.iter().all(|r| r.identity.is_some()));
    assert!(
        rows.iter().all(|r| r.column.schema == "public"),
        "never extensions.spatial_ref_sys: {rows:#?}"
    );
    assert!(rec.take().len() == 1);

    confirm_all(&[
        "plants.latin",
        "plants.kind",
        "plants.gone",
        "plants.other",
        "plants.id",
    ])
    .await;
    assert_eq!(s.unconfirmed_columns(t, id).await.unwrap(), 0);
    // A rename, a retype, a drop and add of the same name, a drop.
    migrate("alter table plants rename column latin to botanical").await;
    migrate("alter table plants alter column kind type varchar(40)").await;
    migrate("alter table plants drop column other; alter table plants add column other text").await;
    migrate("alter table plants drop column gone").await;
    let rows = live((*s).clone()).await;
    assert_eq!(
        get(&rows, "plants.botanical").unconfirmed_reason,
        Some(UnconfirmedReason::Renamed)
    );
    assert_eq!(
        get(&rows, "plants.kind").unconfirmed_reason,
        Some(UnconfirmedReason::Retyped)
    );
    assert_eq!(
        get(&rows, "plants.other").unconfirmed_reason,
        Some(UnconfirmedReason::Recreated)
    );
    assert!(
        get(&rows, "plants.id").confirmed.is_some(),
        "untouched: still confirmed"
    );
    assert!(rows.iter().all(|r| r.column.column != "gone"));
    // A rename onto the dropped name: no primary key collision, unconfirmed.
    migrate("alter table plants rename column botanical to gone").await;
    let rows = live((*s).clone()).await;
    assert_eq!(
        get(&rows, "plants.gone").unconfirmed_reason,
        Some(UnconfirmedReason::Renamed)
    );
    // The manifest holds only the confirmed column (wave decision 2).
    let dc = head_classes(&w.s, t, id).await;
    assert_eq!(dc.keys().collect::<Vec<_>>(), vec!["public.plants.id"]);
    // A table swap: a new table takes the name.
    confirm_all(&["plants.gone"]).await;
    migrate(
        "alter table plants rename to plants_old; \
         create table plants (id integer primary key, gone text)",
    )
    .await;
    let rows = live((*s).clone()).await;
    assert_eq!(
        get(&rows, "plants.gone").unconfirmed_reason,
        Some(UnconfirmedReason::TableChanged)
    );
    assert_eq!(
        get(&rows, "plants_old.gone").unconfirmed_reason,
        Some(UnconfirmedReason::Renamed)
    );
    assert!(head_classes(&w.s, t, id).await.is_empty());
    assert!(rows.iter().all(|r| r.column.table != "spatial_ref_sys"));
    // The lens follows the store: every column is personal now.
    let cols = s
        .list_columns(&a, id, false, PageRequest::default())
        .await
        .unwrap();
    assert!(
        cols.items
            .iter()
            .all(|c| c.data_class == DataClass::Personal)
    );
    let _ = engine.drop_database(&dbrow.database_ref()).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn postgres_restore_reinstates_a_dropped_secret(pool: sqlx::PgPool) {
    use crate::databases::{PgDatabaseStore, backups::BackupStore};
    let (tenant, node, user, version) = seed_pg(&pool).await;
    let ctx = ctx(tenant, user);
    let columns = postgres::PgColumnStore::new(pool.clone());
    let points = PgDatabaseStore::new(pool);
    let live = [pg_col("people", "token", 13, 2, 25)];
    columns.sync(tenant, node, &live, T0).await.unwrap();
    columns
        .confirm(
            &ctx,
            node,
            &[(live[0].column.clone(), DataClass::Secret)],
            version,
        )
        .await
        .unwrap();
    let mark = ruum_dbengine::RestorePointMark {
        at: T0,
        wal_lsn: None,
    };
    let point = points
        .save_point(&ctx, node, "before_migration", None, &mark)
        .await
        .unwrap();
    columns.sync(tenant, node, &[], T1).await.unwrap();
    let facts = points.point_facts(tenant, node, point).await.unwrap();
    columns
        .keep_classes(
            tenant,
            node,
            None,
            &live,
            &facts.classes.unwrap(),
            user,
            version,
            T2,
        )
        .await
        .unwrap();
    let restored = columns.list(tenant, node).await.unwrap();
    let token = restored
        .iter()
        .find(|r| r.is_live() && r.column == live[0].column)
        .unwrap();
    assert_eq!(effective_class(token), DataClass::Secret);
}
