# The bulk question "which of these are inside the folder" reads the nodes of every tenant.
# Security rule: every query filters by tenant (nodes/postgres.rs, `inside`).
# The test turns the forced row-level security off: with it, the database still holds the query.
DESCRIPTION="The first step of inside() does not filter by tenant"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/(select id, parent_id from nodes where )tenant_id = \$1( and id = any)/$1\$1::uuid is not null$2/'
TESTS="-p ruum-core --lib nodes::conformance::postgres_inside_filters_by_tenant_without_rls"
PLACEHOLDER=0
