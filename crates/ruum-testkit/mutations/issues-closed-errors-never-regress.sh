DESCRIPTION="a closed monitoring issue ignores a new occurrence"
FILE="crates/ruum-core/src/issues/errors.rs"
PERL='s/if row\.status == IssueStatus::Closed/if false \&\& row.status == IssueStatus::Closed/'
TESTS="-p ruum-core --lib issues::tests::monitoring::counts_do_not_version_and_a_closed_issue_regresses -- --exact"
PLACEHOLDER=0
