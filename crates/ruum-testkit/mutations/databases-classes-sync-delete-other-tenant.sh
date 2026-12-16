# The delete of the column rows in a Postgres sync (card K-1; backlog T-269) names another
# tenant. Security rule: every query filters by tenant_id (CLAUDE.md, design section 2.6). The
# sync locks the tenant's own databases row first and node IDs are unique over all tenants, so
# a delete without the filter removes the same rows and no test can tell; the mutation turns
# the filter to another tenant instead, so a sync that changes rows keeps the old ones and its
# inserts collide. Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres column sync deletes with 'tenant_id <> \$1'"
FILE="crates/ruum-core/src/databases/classes/postgres.rs"
PERL='s/sqlx::query\("delete from database_columns where tenant_id = \$1 and node_id = \$2"\)/sqlx::query("delete from database_columns where tenant_id <> \$1 and node_id = \$2")/'
TESTS="-p ruum-core --lib databases::classes::tests::postgres_store_conforms -- --exact"
PLACEHOLDER=0
