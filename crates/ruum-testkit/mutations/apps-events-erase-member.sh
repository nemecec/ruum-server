# A removed member stays in the events (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a removed member stays in the events"
FILE="migrations/0101_app_events.sql"
PERL='s/create trigger app_events_member_erasure after delete on memberships/create trigger app_events_member_erasure after insert on memberships/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_triggers_erase_people -- --exact"
PLACEHOLDER=0
