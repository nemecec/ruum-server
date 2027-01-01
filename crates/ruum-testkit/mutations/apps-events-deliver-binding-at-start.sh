# An event starts for an app whose binding ended during the wake (card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="an event starts for an app whose binding ended during the wake"
FILE="crates/ruum-core/src/apps/events/delivery.rs"
PERL='s/if let Err\(reason\) = self\s*\.may_get\(r\.tenant_id, &h, Some\(to\.deployment\)\)\s*\.await\? \{/if false {\n            let reason = NotCalled::Error;/'
TESTS="-p ruum-runtime-api --test t6_world deliveries::a_binding_that_ends_during_the_wake_gives_no_request -- --exact"
PLACEHOLDER=0
