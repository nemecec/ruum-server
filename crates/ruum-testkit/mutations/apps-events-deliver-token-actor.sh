# The token of an event looks like a call of the publisher (card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the token of an event looks like a call of the publisher"
FILE="crates/ruum-core/src/apps/events/delivery.rs"
PERL='s/"actor": "event",/"actor": "app",/'
TESTS="-p ruum-core --lib apps::bindings::tests::deliveries::an_event_comes_with_its_body_and_a_token_that_gives_no_right -- --exact"
PLACEHOLDER=0
