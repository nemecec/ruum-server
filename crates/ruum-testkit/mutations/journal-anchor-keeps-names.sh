# Card ERASE-1. Privacy rule: what stays of a deleted journal entry holds IDs, roles and kinds only.
DESCRIPTION="the kept facts of deleted journal entries hold names"
FILE="crates/ruum-core/src/journal/anchors.rs"
PERL='s/parent_after\(entry\), only\(d, &keys\)/parent_after(entry), { let _ = \&keys; d.clone() }/'
TESTS="-p ruum-core --lib journal::anchors::tests::an_anchor_holds_ids_and_roles_only -- --exact"
PLACEHOLDER=0
