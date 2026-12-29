# The erasure of a person changes another tenant (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the erasure of a person changes another tenant"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/set on_behalf_of \= null where tenant_id \= \$1 and id in \(/set on_behalf_of = null where \$1::uuid is not null and id in (/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
