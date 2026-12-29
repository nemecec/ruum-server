# The route answers without the token of the gateway (card GW-FEED).
DESCRIPTION="the route of the feed needs no credential"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/(async fn invalidations\(.*?)if !report_caller\(&s, &headers\)/$1if false \&\& !report_caller(\&s, \&headers)/s'
TESTS="-p ruum-api --lib internal::tests::invalidations_endpoint_auth_bounds_and_long_poll -- --exact"
PLACEHOLDER=0
