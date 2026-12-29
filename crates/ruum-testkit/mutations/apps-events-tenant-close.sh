# A settled event of another tenant is counted down (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a settled event of another tenant is counted down"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/set open \= open \- 1 where tenant_id \= \$1 and id \= \$2\"/set open = open - 1 where \$1::uuid is not null and id = \$2"/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
