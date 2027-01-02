# Two servers make two deliveries of one change (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="two servers make two deliveries of one change"
FILE="crates/ruum-core/src/apps/events/postgres/nodes.rs"
PERL='s/and last_seq = \$3 for no key update/and \$3::bigint is not null for no key update/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::a_place_is_taken_once -- --exact"
PLACEHOLDER=0
