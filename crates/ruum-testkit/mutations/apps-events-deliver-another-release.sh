# The request of one release goes to the next one (card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the address of an event is given though another release is live"
FILE="crates/ruum-core/src/apps/events/delivery.rs"
PERL='s/\.may_get\(r\.tenant_id, &h, Some\(q\.deployment_id\)\)/.may_get(r.tenant_id, \&h, None)/'
TESTS="-p ruum-core --lib apps::bindings::tests::deliveries::a_release_between_two_tries_gives_no_address -- --exact"
PLACEHOLDER=0
