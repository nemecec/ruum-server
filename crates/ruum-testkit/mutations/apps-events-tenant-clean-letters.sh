# The clean-up deletes the dead letters of another tenant (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the clean-up deletes the dead letters of another tenant"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/\"delete from app_event_deliveries where tenant_id \= \$1 and state in \(\x27dead\x27\, \x27dropped\x27\)/"delete from app_event_deliveries where \$1::uuid is not null and state in (\x27dead\x27, \x27dropped\x27)/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
