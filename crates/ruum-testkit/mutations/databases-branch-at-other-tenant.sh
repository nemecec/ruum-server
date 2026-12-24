# The branch_at lookup of insert_branch on Postgres (card D-3b; backlog T-269) reads another
# tenant's row. Security rule: every query filters by tenant_id (CLAUDE.md, design section 2.6).
# Node IDs are unique over all tenants, so a lookup without the filter finds the same row and
# no test can tell; the mutation turns the filter to another tenant instead, so the lookup that
# writes the journal entry finds nothing. Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres branch_at lookup reads 'tenant_id <> \$1'"
FILE="crates/ruum-core/src/databases/mod.rs"
PERL='s/(let branch_at: OffsetDateTime =\s+sqlx::query_scalar\(\s*"select branch_at from databases where )tenant_id = \$1/${1}tenant_id <> \$1/'
TESTS="-p ruum-core --lib databases::tests::postgres_store_writes_a_branch_in_one_transaction -- --exact"
PLACEHOLDER=0
