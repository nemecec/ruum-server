# The purge of an app deletes the events of another tenant (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the purge of an app deletes the events of another tenant"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/\"delete from app_events where tenant_id \= \$1 and id in \( \\\n                     select id from app_events/"delete from app_events where \$1::uuid is not null and id in ( \\\n                     select id from app_events/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
