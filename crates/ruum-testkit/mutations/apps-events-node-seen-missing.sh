# A request goes out though nobody said which state it has (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a request goes out though nobody said which state it has"
FILE="crates/ruum-core/src/apps/events/delivery.rs"
PERL='s/(what it has\.\n\s*)None => return no\(NotCalled::Error\),/$1None => {}/'
TESTS="-p ruum-core --lib apps::bindings::tests::nodes::a_change_after_the_start_stops_the_request -- --exact"
PLACEHOLDER=0
