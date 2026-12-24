# A failed run of an approved statement does not say that the approval is used up (card A2W).
# Security rule: every use of an approval is logged with it, also when the run fails.
DESCRIPTION="a run that fails after its approval is logged without it"
FILE="crates/ruum-core/src/databases/query/mod.rs"
PERL='s/trace\.approval_id = Some\(approval_id\);//'
TESTS="-p ruum-core --lib databases::query::tests::an_approval_holds_only_while_every_right_and_the_tables_hold -- --exact"
PLACEHOLDER=0
