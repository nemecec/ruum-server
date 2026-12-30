# The end of a try changes the subscription of another tenant (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the end of a try changes the subscription of another tenant"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/waiting \= waiting \- \$7 where tenant_id \= \$1 and id \= \$2\"/waiting = waiting - \$7 where \$1::uuid is not null and id = \$2"/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
