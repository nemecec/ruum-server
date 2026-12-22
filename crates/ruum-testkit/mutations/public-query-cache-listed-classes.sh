# Card CORE-3 (Kimi review of CORE-3c, finding 2) mutation: the cache key of a public query has only
# the classes of the listed tables, so an answer in the order of an index stays in the cache after a
# column of the unlisted table behind a listed view becomes hidden.
# Security rule: the order of the rows of a public query tells nothing about a hidden column.
# Needs RUUM_DBHOST_URL (eval "$(scripts/dev.sh env)").
CARD="CORE-3"
DESCRIPTION="the public query cache ignores the classes of tables behind a listed view"
FILE="crates/ruum-core/src/databases/query/postgres_mask.rs"
PERL='s/\.map\(String::as_str\)\s*\.chain\(self\.table_names\(\)\)\s*\.collect\(\);\s*let mut h/.map(String::as_str).collect();\n        let mut h/'
TESTS="-p ruum-core --lib databases::query::postgres_mask::engine_tests::a_cached_public_answer_ends_when_a_column_behind_a_view_is_hidden -- --exact"
PLACEHOLDER=0
