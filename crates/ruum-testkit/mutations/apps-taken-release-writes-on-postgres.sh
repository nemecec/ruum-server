# The Postgres store does not check who owns the record of a release (card PUBLISH-2).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="hold_fence ignores the owner"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/deployment_id = \$2 and owner_id = \$3 for share/deployment_id = \$2 and \$3::uuid is not null for share/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_filters_by_tenant_without_rls -- --exact"
PLACEHOLDER=0
