# Postgres API binding revocation drops its tenant_id filter when checking sibling rows (card
# B-3b). Security rule: every SQL query filters by tenant_id (CLAUDE.md).
DESCRIPTION="Postgres API binding revoke drops tenant_id filter"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/"select exists \(select 1 from app_bindings where tenant_id = \$1 \\/"select exists (select 1 from app_bindings where \$1::uuid is not null \\/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_store_filters_by_tenant_without_rls -- --exact"
PLACEHOLDER=0
