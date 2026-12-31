# A subscription outlives a binding whose end failed half way (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a subscription outlives a binding whose end failed half way"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/self\.subscriptions\(\)\.end_with\(ctx\.tenant, rows\)\.await\?;//'
TESTS="-p ruum-core --lib apps::bindings::tests::subscriptions::a_binding_that_ends_takes_its_subscription -- --exact"
PLACEHOLDER=0
