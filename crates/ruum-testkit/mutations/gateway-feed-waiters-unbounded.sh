# The invalidation feed route does not bound concurrent long-poll waiters (card GW-FEED, Rule 6).
DESCRIPTION="the invalidation feed route leaves concurrent long-poll waiters unbounded"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/let Ok\(_slot\) = s\.gateway_invalidation_waiters\.clone\(\)\.try_acquire_owned\(\) else \{/let _slot = s.gateway_invalidation_waiters.clone().try_acquire_owned(); if false {/'
TESTS="-p ruum-api --lib internal::tests::invalidations_endpoint_auth_bounds_and_long_poll -- --exact"
PLACEHOLDER=0
