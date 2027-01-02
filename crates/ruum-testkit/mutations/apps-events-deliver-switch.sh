# Events are delivered with the switch off (card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="events are delivered with the switch off"
FILE="crates/ruum-core/src/apps/events/delivery.rs"
PERL='s/if !self\.s\.apps\.events_enabled\(\) \|\| q\.limit == 0 \{/if q.limit == 0 {/'
TESTS="-p ruum-core --lib apps::bindings::tests::deliveries::an_app_that_may_not_run_gets_nothing_and_loses_nothing -- --exact"
PLACEHOLDER=0
