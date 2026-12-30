DESCRIPTION="a slot of the request counts ends by the wall clock only"
FILE="crates/ruum-gateway/src/metrics.rs"
PERL='s/ \|\| mono\.saturating_duration_since\(self\.started\) >= age//'
TESTS="-p ruum-gateway --lib metrics::tests::a_slot_follows_the_clock_when_it_goes_back"
