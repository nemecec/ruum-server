# The last check of the approver reads the rights as they were when the request came.
# Security rule: a right that ended before the statement runs allows nothing, also when another
# server applied the end during the wait (decision 0002-4; integration of run 48).
DESCRIPTION="the approver of a statement is checked against old relationships"
FILE="crates/ruum-core/src/databases/access/approvals/mod.rs"
PERL='s/self\.fresh_rights\(tenant\)\.await\?;//'
TESTS="-p ruum-core --lib databases::query::tests::the_checks_after_the_wait_read_the_newest_rights -- --exact"
PLACEHOLDER=0
