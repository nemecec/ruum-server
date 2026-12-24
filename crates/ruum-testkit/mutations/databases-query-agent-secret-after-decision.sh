# A column that became secret while an approved change waited (card A2W, review).
# Security rule: the classes are read again before the approval is taken.
DESCRIPTION="the classes are not read again before the run"
FILE="crates/ruum-core/src/databases/query/mod.rs"
PERL='s/(trace\.grant_id = now\.grant_id;\s*)if schema_change \{/$1if false {/'
TESTS="-p ruum-core --lib databases::query::tests::an_approved_rename_stops_when_the_column_becomes_secret_while_it_waits -- --exact"
PLACEHOLDER=0
