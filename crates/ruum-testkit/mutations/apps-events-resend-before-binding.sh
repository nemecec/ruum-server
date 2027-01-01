# An event from before the present binding is taken for one that can be sent again, and its dead letter is lost (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="an event from before the present binding is taken for one that can be sent again, and its dead letter is lost"
FILE="crates/ruum-core/src/apps/events/resend.rs"
PERL='s/\|at\| active_since\.max\(at\)/|_| active_since/'
TESTS="-p ruum-core --lib apps::bindings::tests::resend::a_release_that_adds_a_scope_loses_no_dead_letter -- --exact"
PLACEHOLDER=0
