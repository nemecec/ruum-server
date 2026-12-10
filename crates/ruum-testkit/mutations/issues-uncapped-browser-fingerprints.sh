DESCRIPTION="browser errors can file an unlimited number of issues"
FILE="crates/ruum-core/src/issues/errors.rs"
PERL='s/else if g\.browser/else if false \&\& g.browser/'
TESTS="-p ruum-core --lib issues::tests::monitoring::forged_browser_fingerprints_are_capped_in_the_sender_app_and_hour -- --exact"
PLACEHOLDER=0
