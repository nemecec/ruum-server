# An approved migration does not ask whether the person who approved may still decide right before it takes the
# approval, after the wait and the restore point (card A2W).
# Security rule: a right that ended after the decision ends the approval.
DESCRIPTION="an approved migration runs after the approver lost the right"
FILE="crates/ruum-core/src/databases/migrations.rs"
PERL='s/self\.require_approver\(tenant, node, \*id\)\.await\?;//'
TESTS="-p ruum-core --lib databases::migrations::tests::an_approved_migration_needs_the_right_of_its_approver -- --exact"
PLACEHOLDER=0
