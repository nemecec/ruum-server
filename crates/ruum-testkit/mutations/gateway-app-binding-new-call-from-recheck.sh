# A new call of an app takes the kept answer of a recheck (card LR-3), which also passes a token that
# has ended and is not counted. Security rule: each new call asks the core.
DESCRIPTION="a new call of an app gets the kept answer of a recheck"
FILE="crates/ruum-gateway/src/core_api.rs"
PERL='s/if !q\.recheck \{/if false \&\& !q.recheck {/'
TESTS="-p ruum-gateway --lib only_rechecks_of_app_calls_are_cached"
PLACEHOLDER=0
