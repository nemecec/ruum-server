# A deleted account stays in the events (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a deleted account stays in the events"
FILE="migrations/0102_app_events.sql"
PERL='s/when \(old\.deleted_at is null and new\.deleted_at is not null\)\n    execute function ruum_app_events/when (old.deleted_at is null and false)\n    execute function ruum_app_events/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_triggers_erase_people -- --exact"
PLACEHOLDER=0
