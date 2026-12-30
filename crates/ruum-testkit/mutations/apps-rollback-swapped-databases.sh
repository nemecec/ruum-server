DESCRIPTION="automatic rollback gives the older release a database that it had under another binding"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/planned\.same_as\(b\)\s*&& \(b\.deployment_id == to/(b.deployment_id == to/'
TESTS="-p ruum-core --lib migrations_tests::automatic_rollback::new_database"
PLACEHOLDER=0
