# A preview with capped scopes is refused (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a preview with capped scopes is refused"
FILE="crates/ruum-core/src/apps/events/subscriptions.rs"
PERL='s/Some\(BindingShape::Api \{ scopes, \.\. \}\) => scopes\.iter\(\)\.cloned\(\)\.collect\(\)/Some(BindingShape::Api { .. }) => target.scopes.clone()/'
TESTS="-p ruum-core --lib apps::bindings::tests::subscriptions::a_preview_with_capped_scopes_passes -- --exact"
PLACEHOLDER=0
