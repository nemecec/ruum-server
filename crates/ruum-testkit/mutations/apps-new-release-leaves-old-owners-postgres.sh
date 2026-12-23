# A new release does not take the older records of its app (card PUBLISH-2): a release that lost its live
# switch grants the access of an old version over the new one.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="begin_release_run keeps the owners of older records"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/set owner_id = gen_random_uuid\(\)( \\\s+where tenant_id = \$1 and app_node_id = \$2\",)/set owner_id = owner_id$1/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_filters_by_tenant_without_rls -- --exact"
PLACEHOLDER=0
