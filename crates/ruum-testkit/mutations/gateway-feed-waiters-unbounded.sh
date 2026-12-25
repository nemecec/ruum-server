# The route takes any number of waiting requests (card GW-FEED).
DESCRIPTION="the route of the feed has no limit of waiting requests"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/let Ok\(_slot\) = s\.gateway_invalidation_waiters\.try_acquire\(\) else \{/let _slot = s.gateway_invalidation_waiters.try_acquire(); if false {/'
TESTS="-p ruum-api --lib internal::tests::invalidations_endpoint_auth_bounds_and_long_poll -- --exact"
PLACEHOLDER=0
