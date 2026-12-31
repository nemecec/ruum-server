# The subscriptions that end are of every tenant (card R-6b2; section 16 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the subscriptions that end are of every tenant"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/(update app_event_subscriptions set scopes = coalesce.{0,300}?where )tenant_id = \$1/$1\$1::uuid is not null/s'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_a_twin_with_the_same_ids_touches_nothing -- --exact"
PLACEHOLDER=0
