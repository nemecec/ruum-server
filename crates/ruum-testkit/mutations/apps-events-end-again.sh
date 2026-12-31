# A late sync gives a subscription to a binding that ended (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a late sync gives a subscription to a binding that ended"
FILE="crates/ruum-core/src/apps/bindings.rs"
PERL='s/if let Err\(e\) = self\.subscriptions\(\)\.end_with\(ctx\.tenant, rows\)\.await/if let Err(e) = Ok::<(), Error>(())/'
TESTS="-p ruum-core --lib apps::bindings::tests::subscriptions::a_binding_that_ends_takes_its_subscription -- --exact"
PLACEHOLDER=0
