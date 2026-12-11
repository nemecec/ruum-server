DESCRIPTION="a closed monitoring issue ignores a new occurrence"
FILE="crates/ruum-core/src/issues/errors.rs"
# The check in route_error (the one with `&ctx`): since the O-3a review fixes, the overflow
# parent's check in more_errors comes first in the file, and a pattern without the anchor broke
# that one instead (the strict nightly of integration run 27 reported SURVIVED; T-221).
PERL='s/if row\.status == IssueStatus::Closed \{(\s+self\.edit_group\(s, &ctx,)/if false \&\& row.status == IssueStatus::Closed {$1/'
TESTS="-p ruum-core --lib issues::tests::monitoring::counts_do_not_version_and_a_closed_issue_regresses -- --exact"
PLACEHOLDER=0
