//! The purge of a large folder must not take a time that grows with the square of its size (card
//! CORE-3, reviews 1 and 2). Postgres checks each deleted row against every foreign key that names
//! its table; `nodes`, `versions` and `uploads` (a completed upload keeps its row) get rows for each
//! file of a workspace, so their keys to nodes and versions need an index that the check can use.

/// Every foreign key of `nodes`, `versions` and `uploads` to `nodes` or `versions` has a valid index that
/// starts with its two columns, and whose condition, if any, is only `<column> is not null`
/// (the check compares the column with a value, so Postgres can still use such an index).
#[sqlx::test(migrations = "../../migrations")]
async fn the_foreign_keys_that_a_purge_checks_have_an_index(pool: sqlx::PgPool) {
    let keys: Vec<(String, String, bool)> = sqlx::query_as(
        "select c.conrelid::regclass::text, a.attname::text, exists ( \
           select 1 from pg_index i where i.indrelid = c.conrelid and i.indisvalid \
           and i.indkey[0] = c.conkey[1] and i.indkey[1] = c.conkey[2] \
           and (i.indpred is null or pg_get_expr(i.indpred, i.indrelid) \
                = format('(%I IS NOT NULL)', a.attname))) \
         from pg_constraint c \
         join pg_attribute a on a.attrelid = c.conrelid and a.attnum = c.conkey[2] \
         where c.contype = 'f' and cardinality(c.conkey) = 2 \
         and c.conrelid in ('nodes'::regclass, 'versions'::regclass, 'uploads'::regclass) \
         and c.confrelid in ('nodes'::regclass, 'versions'::regclass) \
         order by 1, 2",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let expected = [
        ("nodes", "head_version"),
        ("nodes", "parent_id"),
        ("uploads", "node_id"),
        ("uploads", "parent_id"),
        ("versions", "node_id"),
        ("versions", "restored_from"),
    ];
    let expected: Vec<(String, String, bool)> = expected
        .iter()
        .map(|(t, c)| (t.to_string(), c.to_string(), true))
        .collect();
    assert_eq!(keys, expected);
}
