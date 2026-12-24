# The fingerprint of an approval leaves out what a view selects (card A2W, review).
# Security rule: an approval holds only for the views as they were.
DESCRIPTION="a view made again keeps the approval"
FILE="crates/ruum-core/src/databases/query/agent_statements.rs"
PERL='s/forms\.extend\(views\.iter\(\)\.map\(\|v\| format!\("\{v:\?\}"\)\)\);//'
TESTS="-p ruum-core --lib databases::query::tests::an_approval_of_a_view_ends_when_the_view_is_made_again -- --exact"
PLACEHOLDER=0
