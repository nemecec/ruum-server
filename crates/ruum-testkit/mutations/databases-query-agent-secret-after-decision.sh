# A column that became secret after the decision (card A2W, review).
# Security rule: the classes are read again before the approval is taken.
DESCRIPTION="the classes are not read again before the run"
FILE="crates/ruum-core/src/databases/query/mod.rs"
PERL='s/(trace\.grant_id = now\.grant_id;\s*)if schema_change \{/$1if false {/'
TESTS="-p ruum-core --lib databases::query::postgres_mask::engine_tests::an_agents_schema_change_never_moves_a_secret_on_postgres -- --exact"
PLACEHOLDER=0
