# A report keeps an app awake that a usage cap stops (cards LR-2 and I-8).
DESCRIPTION="the activity route ignores a usage cap"
FILE="crates/ruum-core/src/apps/run_gate.rs"
PERL='s/if capped\(\) \{/if false \&\& capped() {/'
TESTS="-p ruum-api --lib internal::tests::upstream_route::the_activity_route_keeps_a_running_app_awake -- --exact"
PLACEHOLDER=0
