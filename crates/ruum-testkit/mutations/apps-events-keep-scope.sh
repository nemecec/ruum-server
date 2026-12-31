# A subscription keeps a scope that its binding lost (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a subscription keeps a scope that its binding lost"
FILE="crates/ruum-core/src/apps/events/mod.rs"
PERL='s/self\.source\.scopes\(\)\.iter\(\)\.filter\(has\)/self.source.scopes().iter().filter(|s| has(s) || true)/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::bindings_that_end_or_lose_a_scope -- --exact"
PLACEHOLDER=0
