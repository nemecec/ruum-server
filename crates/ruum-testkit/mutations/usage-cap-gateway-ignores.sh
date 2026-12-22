# The gateway's upstream route does not ask the usage caps (card I-8): a stopped preview starts
# again with the next request.
DESCRIPTION="the upstream route ignores a usage cap"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/s\.services\.usage\.stops\(tenant, env\)/false \&\& s.services.usage.stops(tenant, env)/'
TESTS="-p ruum-api --lib internal::tests::upstream_route::a_usage_cap_stops_the_upstream -- --exact"
PLACEHOLDER=0
