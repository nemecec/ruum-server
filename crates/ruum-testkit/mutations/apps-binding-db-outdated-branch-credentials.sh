# A preview on an outdated masked branch still gets a database password at its start (card MAIL-1,
# DATABASES-4).
DESCRIPTION="an outdated branch gives credentials"
FILE="crates/ruum-core/src/apps/bindings/database.rs"
PERL='s/&& !db\.is_current\(tenant, &row, false\)\.await\?/\&\& false/'
TESTS="-p ruum-core --lib apps::bindings::database_tests::an_outdated_branch_serves_no_preview -- --exact"
PLACEHOLDER=0
