# An approval of an agent's statement from a page that does not know the rules of the server counts
# (T-576): the person did not see all that the request names (card DB-GATE-2).
DESCRIPTION="an approval does not name the review rules"
FILE="crates/ruum-core/src/databases/access/approvals/mod.rs"
PERL='s/&& req\.review_rules != Some\(REVIEW_RULES\)/&& false/'
TESTS="-p ruum-core --lib databases::access::approvals::tests::an_approval_names_the_rules_that_the_page_knows"
PLACEHOLDER=0
