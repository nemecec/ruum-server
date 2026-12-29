DESCRIPTION="browser errors can file an unlimited number of issues"
FILE="crates/ruum-core/src/issues/errors.rs"
PERL='s/else if !in_budget/else if false \&\& !in_budget/'
TESTS="-p ruum-core --lib issues::tests::monitoring::forged_browser_fingerprints_are_capped_in_the_sender_app_and_hour -- --exact"
PLACEHOLDER=0
