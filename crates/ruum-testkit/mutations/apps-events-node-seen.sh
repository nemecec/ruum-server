# A request goes out with a state that is not the present one (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a request goes out with a state that is not the present one"
FILE="crates/ruum-core/src/apps/events/delivery.rs"
PERL='s/Some\(seen\) if seen == news\.seen\(\) => \{\}/Some(_) if true => {}/'
TESTS="-p ruum-core --lib apps::bindings::tests::nodes::a_change_after_the_start_stops_the_request -- --exact"
PLACEHOLDER=0
