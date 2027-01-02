# A subscription waits without a limit (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a subscription waits without a limit"
FILE="crates/ruum-core/src/apps/events/postgres/nodes.rs"
PERL='s/NODE_WAITING\.saturating_sub\(u32::try_from\(waiting\)\.unwrap_or\(0\)\)/(NODE_WAITING * 9).saturating_sub(u32::try_from(waiting).unwrap_or(0))/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::a_full_subscription_waits_in_the_journal -- --exact"
PLACEHOLDER=0
