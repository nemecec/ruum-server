# The storage of all tenants is counted down (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the storage of all tenants is counted down"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/set stored_bytes \= stored_bytes \- \$2 where tenant_id \= \$1\"/set stored_bytes = stored_bytes - \$2 where \$1::uuid is not null"/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
