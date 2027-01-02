# An action does not ask when the bindings of the app started (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="an action does not ask when the bindings of the app started"
FILE="crates/ruum-core/src/apps/events/resend.rs"
PERL='s/_ => subscriptions::binding_starts\(&\*d\.store, ctx\.tenant, app\)\.await\?/_ => Vec::new()/'
TESTS="-p ruum-core --lib apps::bindings::tests::resend::a_release_that_adds_a_scope_loses_no_dead_letter -- --exact"
PLACEHOLDER=0
