# publishAppDeployment does not compare the summary_hash with what the publish changes now (card
# CHANGESUM).
DESCRIPTION="a publish goes live although it changes something else than the summary"
FILE="crates/ruum-core/src/apps/changes.rs"
PERL='s/if hash != expected \{/if false \&\& hash != expected {/'
TESTS="-p ruum-core --lib apps::changes::tests::summary_hash_recheck_memory -- --exact"
PLACEHOLDER=0
