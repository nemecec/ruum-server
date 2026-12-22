# The core takes request counts from anybody who reaches the internal listener (card I-8;
# independent Kimi review, I8-01). Rule: only the gateway's credential changes the usage of a space.
DESCRIPTION="a forged report of request counts is stored"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/(async fn metrics\([^\n]*\n        )if !report_caller\(&s, &headers\)/${1}if false \&\& !report_caller(\&s, \&headers)/'
TESTS="-p ruum-api --lib internal::tests::upstream_route::a_usage_cap_stops_the_upstream -- --exact"
PLACEHOLDER=0
