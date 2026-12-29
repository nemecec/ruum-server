# A purged app keeps what it received (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a purged app keeps what it received"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/and \(app_node_id \= \$2 or target_app_id \= \$2 or target_node_id \= \$2\) \\\n             order by id limit/and (target_app_id = \$2) \\\n             order by id limit/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::purge -- --exact"
PLACEHOLDER=0
