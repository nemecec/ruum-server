# A connection in the context of a tenant can take the platform-wide lease of a sweep (card
# IMAGE-LIFE). Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the sweep leases have no row-level security"
FILE="migrations/0091_app_image_lifecycle.sql"
PERL='s/alter table app_sweep_leases enable row level security;\nalter table app_sweep_leases force row level security;//'
TESTS="-p ruum-core --lib apps::store::conformance::tests::a_tenant_cannot_touch_the_sweep_leases -- --exact"
PLACEHOLDER=0
