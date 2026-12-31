# A delivery starts after its binding lost the scope (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a delivery starts after its binding lost the scope"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/e\.id = d\.event_id and e\.scope = any\(b\.scopes\)/e.id = d.event_id/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::bindings_that_end_or_lose_a_scope -- --exact"
PLACEHOLDER=0
