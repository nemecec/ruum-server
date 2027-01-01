# The named dead letters can be of another subscription (card R-6d1; section 19 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the named dead letters can be of another subscription"
FILE="crates/ruum-core/src/apps/events/postgres/resend.rs"
PERL='s/and d\.subscription_id = \$2 (and d\.state = .dead.)/and \$2::uuid is not null $1/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::redelivery -- --exact"
PLACEHOLDER=0
