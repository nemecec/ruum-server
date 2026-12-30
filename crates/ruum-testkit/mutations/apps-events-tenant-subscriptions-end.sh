# The sync of an app ends the subscriptions of another tenant (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the sync of an app ends the subscriptions of another tenant"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/ended_at \= clock_timestamp\(\) \\\n             where tenant_id \= \$1 and app_node_id \= \$2 and state/ended_at = clock_timestamp() \\\n             where \$1::uuid is not null and app_node_id = \$2 and state/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
