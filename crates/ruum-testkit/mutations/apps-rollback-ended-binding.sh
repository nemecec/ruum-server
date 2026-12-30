DESCRIPTION="automatic rollback gives the older release a database that it had given up"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/b\.revoked_at\.is_none\(\) && !to\.is_before/!to.is_before/'
TESTS="-p ruum-core --lib migrations_tests::automatic_rollback::new_database"
PLACEHOLDER=0
