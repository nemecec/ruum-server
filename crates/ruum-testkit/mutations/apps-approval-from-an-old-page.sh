# An approval from a page that does not know the review rules of the server is taken (card APPROVER,
# independent Kimi review): the person did not see all that the request names.
DESCRIPTION="an approval from an old page is taken"
FILE="crates/ruum-core/src/apps/approvals.rs"
PERL='s/if approve && req\.review_rules != Some\(REVIEW_RULES\)/if false \&\& req.review_rules != Some(REVIEW_RULES)/'
TESTS="-p ruum-core --lib apps::approvals::tests::an_approval_from_a_page_of_the_release_before_is_refused -- --exact"
PLACEHOLDER=0
