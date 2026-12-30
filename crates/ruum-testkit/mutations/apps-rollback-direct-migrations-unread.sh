DESCRIPTION="automatic rollback ignores the history of its databases"
FILE="crates/ruum-core/src/databases/migrations.rs"
PERL='s/SchemaSince::Changed => Err\(rollback_schema_changed\(\)\)/SchemaSince::Changed => Ok(locks)/'
TESTS="-p ruum-core --lib migrations_tests::automatic_rollback::rollback_safety"
PLACEHOLDER=0
