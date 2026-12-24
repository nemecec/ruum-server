# Reading a purge tombstone in Postgres without filtering by tenant_id leaks another tenant's
# tombstone when RLS is off (card IMAGE-LIFE, backlog T-301).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="purge_tombstone omits tenant_id filter in Postgres"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/(select purged_at from app_image_purge_tombstones \\\s*where )tenant_id = \$1 and /${1}\$1::uuid is not null and /'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_filters_by_tenant_without_rls -- --exact"
PLACEHOLDER=0
