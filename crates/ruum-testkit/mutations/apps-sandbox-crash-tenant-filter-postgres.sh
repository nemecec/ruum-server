# The Postgres read of a sandbox slot's last crash forgets its tenant filter (card SANDBOX-2).
# Security rule: every query filters by tenant_id (CLAUDE.md, design section 2.6). The test turns
# FORCE row-level security off, so only the query filter keeps tenant B away from tenant A's row.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres read of the last sandbox crash drops 'tenant_id = \$1'"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/(select crashed_instance, crashed_at from sandbox_slots \\\s*where )tenant_id = \$1/${1}\$1::uuid is not null/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_filters_by_tenant_without_rls -- --exact"
PLACEHOLDER=0
