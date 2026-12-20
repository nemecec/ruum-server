# The core does not count the app-to-app checks of the internal gateway and issueBindingToken
# (card B-3b; review of B-3b, required change 2). Security rule: a hostile app cannot load the
# shared core and the called app without limit (design 9.10, rate limits).
DESCRIPTION="internal gateway app-to-app checks are not rate limited"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/if counted && let Some\(retry_after\) = self\.s\.app_calls\.hit\(c\.tenant_id, c\.principal\)/if counted \&\& let Some(retry_after) = None::<u64>/'
TESTS="-p ruum-runtime-api --test t6_world app_to_app_checks_are_rate_limited_per_caller"
PLACEHOLDER=0
