//! `truncate_tables` (card A2W): the engine empties plain tables as their owner, so no code of the
//! tenant runs there and no table outside the list changes.

use super::*;
use crate::TRUNCATE_PLAIN_TABLES;
use std::time::Duration;

async fn script(engine: &PostgresEngine, f: &Fixture<'_>, sql: &str) {
    let mut conn = session(engine, f.db(), RoleKind::Owner).await;
    psql(&mut conn, sql).await.expect(sql);
    close(conn).await;
}

async fn truncate(
    engine: &PostgresEngine,
    f: &Fixture<'_>,
    tables: &[&str],
    check_only: bool,
) -> Result<(), EngineError> {
    let tables: Vec<String> = tables.iter().map(|t| t.to_string()).collect();
    engine
        .truncate_tables(f.db(), &tables, Duration::from_secs(10), check_only)
        .await
}

async fn rows(f: &Fixture<'_>, table: &str) -> i64 {
    let out = f
        .run(
            RoleKind::Owner,
            StatementMode::Read,
            &format!("SELECT count(*) FROM {table}"),
            vec![],
        )
        .await
        .expect(table);
    match out.rows[0][0] {
        Value::Int(n) => n,
        ref other => panic!("{other:?}"),
    }
}

fn refused(r: Result<(), EngineError>, what: &str) {
    match r {
        Err(EngineError::StatementNotAllowed(rule))
            if rule == TRUNCATE_PLAIN_TABLES || rule == "tenant_code_on_live" => {}
        other => panic!("{what}: {other:?}"),
    }
}

const TABLES: &str = "
CREATE TABLE a (id integer PRIMARY KEY);
CREATE TABLE \"B \"\"x\" (id integer);
CREATE TABLE ref (id integer REFERENCES a (id));
CREATE TABLE parent (id integer);
CREATE TABLE child () INHERITS (parent);
CREATE TABLE parts (id integer) PARTITION BY RANGE (id);
CREATE TABLE part1 PARTITION OF parts FOR VALUES FROM (0) TO (10);
CREATE VIEW v AS SELECT id FROM a;
CREATE MATERIALIZED VIEW mv AS SELECT 1 AS id;
INSERT INTO a VALUES (1), (2);
INSERT INTO \"B \"\"x\" VALUES (1);
INSERT INTO ref VALUES (1);
INSERT INTO child VALUES (1);
INSERT INTO part1 VALUES (1);";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_plain_tables_are_emptied() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    script(&engine, &f, TABLES).await;

    for (what, tables) in [
        ("another table refers to it", &["a"][..]),
        ("a table with a child", &["parent"]),
        ("a child", &["child"]),
        ("a partitioned table", &["parts"]),
        ("a partition", &["part1"]),
        ("a view", &["v"]),
        ("a materialized view", &["mv"]),
        ("one of several", &["B \"x", "part1"]),
        ("no table", &[]),
    ] {
        for check_only in [true, false] {
            refused(truncate(&engine, &f, tables, check_only).await, what);
        }
    }
    for check_only in [true, false] {
        match truncate(&engine, &f, &["gone"], check_only).await {
            Err(EngineError::Sql { code, .. }) => assert_eq!(code, "42P01"),
            other => panic!("{other:?}"),
        }
    }
    // The check alone changes nothing.
    truncate(&engine, &f, &["a", "ref", "B \"x"], true)
        .await
        .expect("plain tables");
    let counts = async || {
        let mut out = Vec::new();
        for t in ["a", "\"B \"\"x\"", "ref", "parent", "parts"] {
            out.push(rows(&f, t).await);
        }
        out
    };
    assert_eq!(counts().await, [2, 1, 1, 1, 1]);
    // Both sides of a reference in one list, and a name with a quote in it.
    truncate(&engine, &f, &["a", "ref", "B \"x"], false)
        .await
        .expect("plain tables");
    assert_eq!(counts().await, [0, 0, 0, 1, 1]);
}

/// What another session commits between the first check and the lock is found under the lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_right_before_the_truncate_is_found() {
    let Some(engine) = engine().await else { return };
    let f = Fixture::new(&engine).await;
    script(
        &engine,
        &f,
        "CREATE TABLE t (id integer PRIMARY KEY); INSERT INTO t VALUES (1);",
    )
    .await;
    // A built-in trigger function: the trigger itself is what the check must find.
    for (what, make, undo) in [
        (
            "a trigger",
            "CREATE TRIGGER spy BEFORE TRUNCATE ON t FOR EACH STATEMENT \
             EXECUTE FUNCTION suppress_redundant_updates_trigger()",
            "DROP TRIGGER spy ON t",
        ),
        (
            "a child table",
            "CREATE TABLE c () INHERITS (t)",
            "DROP TABLE c",
        ),
        (
            "a reference",
            "CREATE TABLE r (id integer REFERENCES t (id))",
            "DROP TABLE r",
        ),
        (
            "a function elsewhere in the database",
            "CREATE FUNCTION f() RETURNS integer LANGUAGE sql AS 'SELECT 1'",
            "DROP FUNCTION f()",
        ),
    ] {
        *engine.between_checks.lock() = Some(make.to_string());
        refused(truncate(&engine, &f, &["t"], false).await, what);
        assert!(engine.between_checks.lock().is_none(), "{what}: it ran");
        assert_eq!(rows(&f, "t").await, 1, "{what}");
        script(&engine, &f, undo).await;
    }
    truncate(&engine, &f, &["t"], false).await.expect("plain");
    assert_eq!(rows(&f, "t").await, 0);
}
