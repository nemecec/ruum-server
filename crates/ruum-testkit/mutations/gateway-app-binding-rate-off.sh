# The core does not count the app_binding checks of the app gateway (card B-3b; review of B-3b,
# required change 2). Security rule: app-to-app calls are rate limited per calling principal.
DESCRIPTION="gateway app_binding checks are not rate limited"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/if !recheck && let Some\(retry_after\)/if false \&\& !recheck \&\& let Some(retry_after)/'
TESTS="-p ruum-gateway --test t6_world app_binding_checks_are_rate_limited -- --exact"
PLACEHOLDER=0
