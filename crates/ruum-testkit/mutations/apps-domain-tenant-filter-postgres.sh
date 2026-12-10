# The Postgres read of one custom domain forgets its tenant filter (card W-5). Security rule:
# every query filters by tenant_id (CLAUDE.md, design section 2.6). The test turns FORCE
# row-level security off on app_domains so only the query filter keeps tenant B away from A.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres custom domain read drops 'tenant_id = \$1'"
FILE="crates/ruum-core/src/apps/domains/postgres.rs"
PERL='s/where tenant_id = \$1 and app_node_id = \$2 and id = \$3"/where \$1::uuid is not null and app_node_id = \$2 and id = \$3"/'
TESTS="-p ruum-core --lib apps::domains::conformance::runner::postgres_domain_store_filters_by_tenant_without_rls -- --exact"
PLACEHOLDER=0
