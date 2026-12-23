# The repair leaves the app roles on a masked branch whose source has a stricter class now, in both
# passes: the preview goes on to read values that are too clear (card MAIL-1, DATABASES-4).
DESCRIPTION="the repair keeps the roles on an outdated branch"
FILE="crates/ruum-core/src/apps/bindings/database.rs"
PERL='s/active\.clear\(\);/let _ = \&mut active;/; s/current && b\.kind/b.kind/'
TESTS="-p ruum-core --lib apps::bindings::database_tests::an_outdated_branch_serves_no_preview -- --exact"
PLACEHOLDER=0
