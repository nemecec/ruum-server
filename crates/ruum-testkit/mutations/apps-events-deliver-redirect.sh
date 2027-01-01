# The delivery of an event follows a redirect of the app (card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the delivery of an event follows a redirect of the app"
FILE="crates/ruum-runtime-api/src/events.rs"
PERL='s/redirect::Policy::none\(\)/redirect::Policy::limited(3)/'
TESTS="-p ruum-runtime-api --test t6_world deliveries::answers_are_bounded_and_no_redirect_is_followed -- --exact"
PLACEHOLDER=0
