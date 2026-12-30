# The clean-up deletes the old events of another tenant (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the clean-up deletes the old events of another tenant"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/delete from app_events e where e\.tenant_id \= \$1 and e\.open \= 0 and e\.id in \(/delete from app_events e where \$1::uuid is not null and e.open = 0 and e.id in (/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
