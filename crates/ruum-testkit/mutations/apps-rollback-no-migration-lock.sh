DESCRIPTION="automatic rollback reads migration history without locking its databases"
FILE="crates/ruum-core/src/databases/migrations.rs"
PERL='s/store\.lock_rollback_databases\(tenant, nodes\)/store.lock_rollback_databases(tenant, \&[])/'
TESTS="-p ruum-core --lib migrations_tests::automatic_rollback::rollback_safety"
PLACEHOLDER=0
