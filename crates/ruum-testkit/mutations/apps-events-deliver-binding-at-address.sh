# The address of an app is given though its binding ended after the start (card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the address of an app is given though its binding ended after the start"
FILE="crates/ruum-core/src/apps/events/delivery.rs"
PERL='s/if let Err\(reason\) = self\s*\.may_get\(r\.tenant_id, &h, Some\(q\.deployment_id\)\)\s*\.await\? \{/if false {\n            let reason = NotCalled::Error;/'
TESTS="-p ruum-core --lib apps::bindings::tests::deliveries::a_binding_that_ended_or_was_narrowed_gives_no_request -- --exact"
PLACEHOLDER=0
