# Mutation: publishAppDeployment stops verifying summary_hash against what publishing changes.
DESCRIPTION="publishAppDeployment skips summary_hash re-check"
FILE="crates/ruum-core/src/apps/changes.rs"
PERL='s/if computed\.summary_hash != expected_hash \{/if false \&\& computed.summary_hash != expected_hash {/'
TESTS=(
  "cargo test -p ruum-core --lib apps::changes::tests::summary_hash_recheck_memory"
)
