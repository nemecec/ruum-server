# The run does not ask whether the person who approved may still decide (card A2W).
# Security rule: a right that ended after the decision ends the approval.
DESCRIPTION="an approval holds after the approver lost the right"
FILE="crates/ruum-core/src/databases/access/approvals/mod.rs"
PERL='s/if person_may_decide\(&a, user, role\) \{/if person_may_decide(\&a, user, role) || true {/'
TESTS="-p ruum-core --lib databases::query::tests::an_approval_holds_only_while_every_right_and_the_tables_hold -- --exact"
PLACEHOLDER=0
