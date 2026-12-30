DESCRIPTION="automatic rollback targets the last live release without proof"
FILE="crates/ruum-core/src/apps/rollback.rs"
PERL='s/row\.artifacts_reclaimed_at\.is_none\(\)\s*&& proven\(store, &row, ended\)\.await\?/row.artifacts_reclaimed_at.is_none()/'
TESTS="-p ruum-core --lib migrations_tests::automatic_rollback::rollback_safety"
PLACEHOLDER=0
