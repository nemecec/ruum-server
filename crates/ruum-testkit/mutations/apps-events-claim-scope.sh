# A claim takes a delivery whose scope the binding lost (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a claim takes a delivery whose scope the binding lost"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/if !taken\.try_get::<bool, _>\("held"\)\? \{/if !(taken.try_get::<bool, _>("held")? || true) {/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::lost_scopes_in_steps -- --exact"
PLACEHOLDER=0
