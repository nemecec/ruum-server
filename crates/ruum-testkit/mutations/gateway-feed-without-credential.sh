# The invalidation feed route accepts requests without the gateway's bearer credential (card GW-FEED, Rule 6).
DESCRIPTION="the invalidation feed route needs no gateway credential"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/(async fn invalidations\(.*?)if !report_caller\(&s, &headers\)/$1if false \&\& !report_caller(\&s, \&headers)/s'
TESTS="-p ruum-api --lib internal::tests::invalidations_endpoint_auth_bounds_and_long_poll -- --exact"
PLACEHOLDER=0
