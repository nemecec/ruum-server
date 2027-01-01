# The routes of event deliveries take a request without the credential (card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the routes of event deliveries take a request without the credential"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/if !known \{/if !known \&\& false {/'
TESTS="-p ruum-runtime-api --test t6_world deliveries::an_event_goes_to_its_receiver_and_its_token_is_good_for_nothing_else -- --exact"
PLACEHOLDER=0
