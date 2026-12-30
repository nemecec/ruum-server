DESCRIPTION="automatic rollback ignores direct migrations"
FILE="crates/ruum-core/src/databases/migrations.rs"
PERL='s/if store\s*\.rollback_schema_changed\(tenant, node, app, target\)\s*\.await\?\s*\{/if false {/'
TESTS="-p ruum-core --lib migrations_tests::automatic_rollback::rollback_safety"
PLACEHOLDER=0
