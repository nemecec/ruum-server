# A schema change of the query API runs next to a migration (card A2W-2).
# Security rule: nothing changes between the check of an agent's schema change and its run.
DESCRIPTION="a schema change of the query API does not wait for the migration lock"
FILE="crates/ruum-core/src/databases/query/mod.rs"
PERL='s/let _lock = if on_migration_path \{/let _lock = if false \&\& on_migration_path {/'
TESTS="-p ruum-core --lib databases::query::tests::a_schema_change_waits_for_the_migration_lock -- --exact"
PLACEHOLDER=0
