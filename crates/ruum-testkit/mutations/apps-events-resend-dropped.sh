# The lists show what Ruum dropped (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the lists show what Ruum dropped"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/( +)DeliveryState::Dead,\n(\s*\];)/$1DeliveryState::Dead,\n$1DeliveryState::Dropped,\n$2/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::lists -- --exact"
PLACEHOLDER=0
