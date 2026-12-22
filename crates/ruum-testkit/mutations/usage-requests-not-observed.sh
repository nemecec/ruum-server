# The core's metrics route does not give the gateway's report to the request meter (card I-8;
# Kimi review 2 of I-8, finding 6).
DESCRIPTION="the requests of the gateway reach no meter"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/s\.services\.usage\.observe_requests\(&slots, now\);//'
TESTS="-p ruum-api --lib internal::tests::upstream_route::a_usage_cap_stops_the_upstream -- --exact"
PLACEHOLDER=0
