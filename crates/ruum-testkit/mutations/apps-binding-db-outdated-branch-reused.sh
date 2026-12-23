# A new preview of a draft reuses a masked branch whose source has a stricter class now (card
# MAIL-1, DATABASES-4).
DESCRIPTION="a preview reuses an outdated branch"
FILE="crates/ruum-core/src/apps/bindings/database.rs"
PERL='s/&& db\.is_current\(ctx\.tenant, &row, true\)\.await\?//'
TESTS="-p ruum-core --lib apps::bindings::database_tests::an_outdated_branch_serves_no_preview -- --exact"
PLACEHOLDER=0
