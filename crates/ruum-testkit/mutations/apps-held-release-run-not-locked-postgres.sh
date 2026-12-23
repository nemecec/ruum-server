# A release does not lock its record while it restores a live database (card PUBLISH-2): another server takes it
# over meanwhile, and what the live app writes then is gone. Needs DATABASE_URL.
DESCRIPTION="the fence of a release reads its record without a lock"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/deployment_id = \$2 and owner_id = \$3 for share/deployment_id = \$2 and owner_id = \$3/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::a_held_release_run_is_not_taken -- --exact"
PLACEHOLDER=0
