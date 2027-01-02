DESCRIPTION="an app that fails at its start because its database is away failed"
FILE="crates/ruum-core/src/apps/rollback/check.rs"
PERL='s/false => unknown\("database_away"\),/false => Step::Result(StartCheckResult::Failed, "database_away"),/'
TESTS="-p ruum-core --lib apps::deployments::migrations_tests::automatic_rollback::a_start_check_blames_no_app_whose_database_is_away -- --exact"
PLACEHOLDER=0
