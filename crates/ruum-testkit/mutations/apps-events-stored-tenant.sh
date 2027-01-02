# The stored bytes of a space count what another space has (card R-6d2; section 20 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the stored bytes of a space count what another space has"
FILE="crates/ruum-core/src/apps/events/postgres/look.rs"
PERL='s/(where )d\.tenant_id = \$1 group by 1/${1}\$1::uuid is not null group by 1/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
