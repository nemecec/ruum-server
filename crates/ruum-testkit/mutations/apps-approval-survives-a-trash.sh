# An agent uses an approval from before a trash after the restore (card PUBLISH-2). Security rule: after a
# restore a person decides again who gets access (card B-1).
DESCRIPTION="an approved publish does not look at a trash since the decision"
FILE="crates/ruum-core/src/apps/deployments.rs"
PERL='s/Some\(at\) if self\.deps\.typed\.trashed_since\(tenant, app, at\)\.await\? =>/Some(at) if at < time::OffsetDateTime::UNIX_EPOCH =>/'
TESTS="-p ruum-core --lib apps::approvals::tests::an_approval_from_before_a_trash_is_not_used_after_the_restore -- --exact"
PLACEHOLDER=0
