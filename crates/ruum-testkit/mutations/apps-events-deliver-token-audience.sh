# The token of an event is for the publisher (card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the token of an event is for the publisher"
FILE="crates/ruum-core/src/apps/events/delivery.rs"
PERL='s/"aud": format!\("app:\{\}", h\.app\.0\)/"aud": format!("app:{}", event.app.0)/'
TESTS="-p ruum-core --lib apps::bindings::tests::deliveries::an_event_comes_with_its_body_and_a_token_that_gives_no_right -- --exact"
PLACEHOLDER=0
