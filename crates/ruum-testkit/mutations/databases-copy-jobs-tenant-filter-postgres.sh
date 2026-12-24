# The Postgres copy-job read forgets its tenant filter (card DBCOPY). Security rule: every query
# filters by tenant_id (CLAUDE.md, design section 2.6). The test turns FORCE row-level security
# off on database_copy_jobs, so only the query filter keeps tenant B away from tenant A's row.
# Needs DATABASE_URL.
CARD="DBCOPY"
DESCRIPTION="Postgres copy job read drops 'tenant_id = \$1'"
FILE="crates/ruum-core/src/databases/copy_jobs.rs"
PERL='s/(pub\(super\) async fn pg_get_copy_job[\s\S]{0,400}from database_copy_jobs where )tenant_id = \$1/${1}\$1::uuid is not null/'
TESTS="-p ruum-core --lib databases::copy_jobs::tests::postgres_copy_jobs_filters_by_tenant_without_rls -- --exact"
PLACEHOLDER=0
