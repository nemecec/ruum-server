# A cursor from before a restore of the database counts as one of now (card GW-FEED).
DESCRIPTION="is_lost ignores the origin of the cursor"
FILE="crates/ruum-core/src/gateway_invalidations/mod.rs"
PERL='s/place\.origin != look\.now\.origin\n\s+\|\| //'
TESTS="-p ruum-core --lib gateway_invalidations::conformance::in_memory::a_cursor_that_is_not_ours_does_no_harm -- --exact"
PLACEHOLDER=0
