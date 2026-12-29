# Room is made with events that still wait or failed (card R-6b1; the threat table of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="room is made with events that still wait or failed"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/where e\.tenant_id \= \$1 and e\.open \= 0 and e\.content is not null \\\n                 order by/where e.tenant_id = \$1 and true and e.content is not null \\\n                 order by/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::room -- --exact"
PLACEHOLDER=0
