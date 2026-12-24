//! The purge of a large folder must not take a time that grows with the square of its size (card
//! CORE-3, reviews 1 and 2 and the Kimi review of CORE-3c). Postgres checks each deleted row against
//! every foreign key that names its table, also when the purge deleted the naming rows before (it
//! still reads the dead ones). So every such key needs an index that the check can use. The keys
//! come from the catalog: a new table with a key to one of these tables fails here without its index.

/// The tables that `PgNodeStore::purge` deletes rows from.
const PURGED: [&str; 8] = [
    "project_publications",
    "node_tags",
    "grants",
    "share_index",
    "share_links",
    "uploads",
    "versions",
    "nodes",
];

/// Every foreign key to a table of [`PURGED`] has a valid index that starts with the columns of the
/// key, and whose condition, if any, is only `<column> is not null` for one of them (the check
/// compares the column with a value, so Postgres can still use such an index). An index that
/// starts with a unique column of the key is as good (`tenants.id`).
#[sqlx::test(migrations = "../../migrations")]
async fn the_foreign_keys_that_a_purge_checks_have_an_index(pool: sqlx::PgPool) {
    let keys: Vec<(String, bool)> = sqlx::query_as(
        "select c.conrelid::regclass::text || '.' || (select string_agg(a.attname, ',' order by k.n) \
             from unnest(c.conkey) with ordinality k(attnum, n) join pg_attribute a \
             on a.attrelid = c.conrelid and a.attnum = k.attnum \
             where a.attname <> 'tenant_id'), \
         exists (select 1 from pg_index i where i.indrelid = c.conrelid and i.indisvalid \
           and ((i.indisunique and i.indnkeyatts = 1 and i.indpred is null \
                 and i.indkey[0] = any(c.conkey)) \
             or (i.indnkeyatts >= cardinality(c.conkey) \
                 and not exists (select 1 from generate_series(0, cardinality(c.conkey) - 1) p \
                   where not i.indkey[p] = any(c.conkey)) \
                 and (i.indpred is null or exists (select 1 from pg_attribute a \
                   where a.attrelid = c.conrelid and a.attnum = any(c.conkey) \
                   and pg_get_expr(i.indpred, i.indrelid) = format('(%I IS NOT NULL)', a.attname)))))) \
         from pg_constraint c where c.contype = 'f' \
         and c.confrelid = any($1::text[]::regclass[]) order by 1",
    )
    .bind(PURGED.as_slice())
    .fetch_all(&pool)
    .await
    .unwrap();
    // The query finds the keys (a wrong one would pass with an empty list).
    for known in [
        "grants.node_id",
        "nodes.head_version",
        "nodes.parent_id",
        "share_index.grant_id",
        "share_index.node_id",
        "share_links.node_id",
        "uploads.node_id",
        "uploads.parent_id",
        "versions.node_id",
        "versions.restored_from",
    ] {
        assert!(keys.iter().any(|(k, _)| k == known), "{known}: {keys:?}");
    }
    let without: Vec<&str> = keys
        .iter()
        .filter(|(_, indexed)| !indexed)
        .map(|(k, _)| k.as_str())
        .collect();
    assert!(
        without.is_empty(),
        "foreign keys that a purge checks with a scan for each deleted row: {without:?}"
    );
}

/// [`PURGED`] names every table that the purge deletes from.
#[test]
fn the_list_of_purged_tables_is_the_one_of_the_purge() {
    let source = include_str!("postgres.rs");
    let start = source
        .find("\"delete from project_publications where")
        .expect("the statements of the purge");
    let statements = &source[start..];
    let statements = &statements[..statements.find("] {").expect("the end of the list")];
    let deleted: Vec<&str> = statements
        .split("\"delete from ")
        .skip(1)
        .map(|s| s.split(' ').next().unwrap())
        .collect();
    assert_eq!(deleted, PURGED);
}
