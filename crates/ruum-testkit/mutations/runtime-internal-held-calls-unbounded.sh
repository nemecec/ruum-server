# The internal gateway holds any number of calls of one tenant while called apps wake (card
# INT-COLD). Rule: the held calls of one tenant are bounded, so one tenant's cold calls cannot
# take every place.
DESCRIPTION="internal gateway holds calls without the per-tenant bound"
FILE="crates/ruum-runtime-api/src/limits.rs"
PERL='s/if h\.tenant\.get\(&tenant\)\.copied\(\)\.unwrap_or\(0\) >= self\.caps\.held_calls_per_tenant \{/if false {/'
TESTS="-p ruum-runtime-api --test t6_world cold::held_calls_are_bounded_per_tenant -- --exact"
PLACEHOLDER=0
