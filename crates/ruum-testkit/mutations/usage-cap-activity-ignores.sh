# A report keeps an app awake that a usage cap stops (cards LR-2 and I-8).
DESCRIPTION="the activity route ignores a usage cap"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/if capped\(s, q\.tenant_id, q\.environment\) \|\| /if /'
TESTS="-p ruum-api --lib internal::tests::upstream_route::the_activity_route_keeps_a_running_app_awake -- --exact"
PLACEHOLDER=0
