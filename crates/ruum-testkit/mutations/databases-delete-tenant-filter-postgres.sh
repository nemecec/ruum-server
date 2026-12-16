# The Postgres delete of a databases row forgets its tenant filter (card D-1; backlog T-269).
# Security rule: every query filters by tenant_id (CLAUDE.md, design section 2.6). The test
# turns FORCE row-level security off on the tables it reads, so only the query filter keeps
# tenant B from deleting tenant A's row. Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres databases delete drops 'tenant_id = \$1'"
FILE="crates/ruum-core/src/databases/mod.rs"
PERL='s/"delete from databases where tenant_id = \$1 and node_id = \$2 \\\n(\s*)returning \{DATABASE_COLUMNS\}"/"delete from databases where \$1::uuid is not null and node_id = \$2 \\\n${1}returning {DATABASE_COLUMNS}"/'
TESTS="-p ruum-core --lib databases::tests::postgres_store_filters_by_tenant_without_rls -- --exact"
PLACEHOLDER=0
