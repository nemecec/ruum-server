DESCRIPTION="a pass without a reason, which an older server writes, proves a release"
FILE="crates/ruum-core/src/apps/rollback.rs"
PERL='s/&& w\.reason\.as_deref\(\) == Some\(PASSED_CLEAN\)/\&\& w.reason.as_deref().is_none_or(|r| r == PASSED_CLEAN)/'
TESTS="-p ruum-core --lib migrations_tests::automatic_rollback::rollback_safety"
PLACEHOLDER=0
