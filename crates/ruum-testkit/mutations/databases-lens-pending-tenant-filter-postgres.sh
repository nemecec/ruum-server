# pg_has_lens_pending drops its tenant_id filter on databases (card DBSAFE).
# Rule: every query filters by tenant_id (CLAUDE.md, design section 2.6).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
CARD="DBSAFE"
DESCRIPTION="pg_has_lens_pending skips tenant_id filter"
FILE="crates/ruum-core/src/databases/migrations/store.rs"
PERL='s/select 1 from databases \\\n\s+where tenant_id = \$1 and node_id = \$2 and lens_pending/select 1 from databases \\\n              where \$1::uuid is not null and node_id = \$2 and lens_pending/'
TESTS="-p ruum-core --lib databases::migrations::tests::postgres_store_database_lens_pending_and_lock_held -- --exact"
PLACEHOLDER=0
