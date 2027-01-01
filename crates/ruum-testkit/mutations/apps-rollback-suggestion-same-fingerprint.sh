DESCRIPTION="one fingerprint for both issues: a rollback after a suggestion opens no issue of its own"
FILE="crates/ruum-core/src/apps/rollback.rs"
PERL='s/let fp = if plan\.kind == SUGGESTED \{/let fp = if false {/'
TESTS="-p ruum-core --lib apps::rollback::tests::suggestions::a_suggestion_does_not_stop_a_later_rollback -- --exact"
PLACEHOLDER=0
