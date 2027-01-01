# A binding without the scope of the event gives a right to it (card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a binding without the scope of the event gives a right to it"
FILE="crates/ruum-core/src/apps/runtime_api.rs"
PERL='s/&& r\.scopes\.iter\(\)\.any\(\|s\| s == scope\)/&& (r.scopes.iter().any(|s| s == scope) || true)/'
TESTS="-p ruum-core --lib apps::bindings::tests::deliveries::a_binding_that_ended_or_was_narrowed_gives_no_request -- --exact"
PLACEHOLDER=0
