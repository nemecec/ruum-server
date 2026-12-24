# An agent uses an approval from before a trash after the restore (card PUBLISH-2). Security rule: after a
# restore a person decides again who gets access (card B-1).
DESCRIPTION="a decision does not keep the last trash before it"
FILE="crates/ruum-core/src/apps/approvals.rs"
PERL='s/a\.trash_seq = d\.trash_seq;/a.trash_seq = i64::MAX;/'
TESTS="-p ruum-core --lib apps::approvals::tests::an_approval_from_before_a_trash_is_not_used_after_the_restore -- --exact"
PLACEHOLDER=0
