# An agent uses an approval from before a trash after the restore (card PUBLISH-2). Security rule: after a
# restore a person decides again who gets access (card B-1).
DESCRIPTION="an approved publish does not look at a trash since the decision"
FILE="crates/ruum-core/src/apps/approvals.rs"
PERL='s/a\.decided_at\.unwrap_or\(a\.created_at\),/crate::now(),/; s/decided_at: taken\.decided_at,/decided_at: None,/'
TESTS="-p ruum-core --lib apps::approvals::tests::an_approval_from_before_a_trash_is_not_used_after_the_restore -- --exact"
PLACEHOLDER=0
