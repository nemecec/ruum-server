# The end of a try changes the delivery of another tenant (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the end of a try changes the delivery of another tenant"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/claim_id \= null\, lease_until \= null\, started_at \= null \\\n         where tenant_id \= \$1 and id \= \$2\"/claim_id = null, lease_until = null, started_at = null \\\n         where \$1::uuid is not null and id = \$2"/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
