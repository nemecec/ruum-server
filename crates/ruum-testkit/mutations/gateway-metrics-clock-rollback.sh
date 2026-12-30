DESCRIPTION="a slot of the request counts goes on after the wall clock went back"
FILE="crates/ruum-gateway/src/metrics.rs"
PERL='s/ \|\| now < self\.start - CLOCK_STEP//'
TESTS="-p ruum-gateway --lib metrics::tests::a_slot_follows_the_clock_when_it_goes_back"
