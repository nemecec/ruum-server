# The purged apps of a space are read without its tenant_id, when row-level security is off
# (card IMAGE-LIFE). Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="purged_apps omits the tenant_id filter in Postgres"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/(select app_node_id from app_image_purge_tombstones \\\n\s*where )tenant_id = \$1 /${1}\$1::uuid is not null /'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_filters_by_tenant_without_rls -- --exact"
PLACEHOLDER=0
