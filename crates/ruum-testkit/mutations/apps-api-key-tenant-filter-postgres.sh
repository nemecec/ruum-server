# The Postgres read of one partner API key forgets its tenant filter (card B-3a). Security rule:
# every query filters by tenant_id (CLAUDE.md, design section 2.6). The test turns row-level
# security off on app_api_keys so only the query filter isolates tenant B from tenant A.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres partner API key read drops 'tenant_id = \$1'"
FILE="crates/ruum-core/src/apps/apis/postgres.rs"
PERL='s/from app_api_keys where tenant_id = \$1 and id = \$2/from app_api_keys where \$1::uuid is not null and id = \$2/'
TESTS="-p ruum-core --lib apps::apis::conformance::runners::postgres_api_key_store_filters_by_tenant_without_rls -- --exact"
PLACEHOLDER=0
