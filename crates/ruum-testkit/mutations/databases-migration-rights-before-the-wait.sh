# The rights of the agent of an approved migration are read before the wait only (card A2W).
# Security rule: a grant that ended before the migration runs allows nothing.
DESCRIPTION="an approved migration runs with a grant that ended during the wait"
FILE="crates/ruum-core/src/databases/migrations.rs"
PERL='s/query::agent_statements::access_now\(self, ctx, db, Role::Manage, ""\)\.await\?;//'
TESTS="-p ruum-core --lib databases::migrations::tests::an_approved_migration_needs_the_right_of_its_approver -- --exact"
PLACEHOLDER=0
