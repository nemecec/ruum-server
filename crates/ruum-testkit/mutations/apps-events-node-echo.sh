# The runtime API does not say which state it sends (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the runtime API does not say which state it sends"
FILE="crates/ruum-runtime-api/src/events.rs"
PERL='s/seen: request\.seen/seen: None/'
TESTS="-p ruum-runtime-api --test t6_world deliveries::a_change_of_the_bound_folder_goes_to_the_app -- --exact"
PLACEHOLDER=0
