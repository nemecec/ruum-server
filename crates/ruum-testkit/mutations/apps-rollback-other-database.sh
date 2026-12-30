DESCRIPTION="automatic rollback gives the older release a database that it got only later"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/&& !to\.is_before\(b\.deployment_id\)//'
TESTS="-p ruum-core --lib migrations_tests::automatic_rollback::new_database"
PLACEHOLDER=0
