# The deliveries of another app are shown (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the deliveries of another app are shown"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/id = \$2 and app_node_id = \$3",\n/id = \$2 and \$3::uuid is not null",\n/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::lists -- --exact"
PLACEHOLDER=0
