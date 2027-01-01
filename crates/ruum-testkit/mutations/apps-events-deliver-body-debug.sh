# The content of an event is in the debug form of an answer (card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the content of an event is in the debug form of an answer"
FILE="crates/ruum-core/src/apps/events/delivery.rs"
PERL='s/write!\(f, "EventBody\(\[\{\} bytes\]\)", self\.0\.len\(\)\)/write!(f, "EventBody({})", self.0)/'
TESTS="-p ruum-core --lib apps::bindings::tests::deliveries::an_event_comes_with_its_body_and_a_token_that_gives_no_right -- --exact"
PLACEHOLDER=0
