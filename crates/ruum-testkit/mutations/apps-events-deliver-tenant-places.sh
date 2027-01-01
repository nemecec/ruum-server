# One space takes all places for deliveries (card R-6c; section 18 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="one space takes all places for deliveries"
FILE="crates/ruum-core/src/apps/events/delivery.rs"
PERL='s/tenant_leases: TENANT_LEASES,/tenant_leases: TENANT_LEASES * 32,/'
TESTS="-p ruum-core --lib apps::bindings::tests::deliveries::a_tenant_has_four_places -- --exact"
PLACEHOLDER=0
