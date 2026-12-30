# The clean-up takes the event from a dead letter (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the clean-up takes the event from a dead letter"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/\(\(select id from app_events where tenant_id \= \$1 and open \= 0 \\\n                and content is not null/((select id from app_events where tenant_id = \$1 and content is not null/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::clean_up -- --exact"
PLACEHOLDER=0
