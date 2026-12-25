# A reader that was away for long is not told that it missed something (card GW-FEED).
DESCRIPTION="is_lost ignores the swept rows"
FILE="crates/ruum-core/src/gateway_invalidations/mod.rs"
PERL='s/look\.swept\.as_ref\(\)\.is_some_and\(\|s\| !after\.covers\(s\)\)/look.swept.as_ref().is_some_and(|s| !after.covers(s) \&\& false)/'
TESTS="-p ruum-core --lib gateway_invalidations::conformance::in_memory::a_reader_that_missed_swept_rows_starts_again -- --exact"
PLACEHOLDER=0
