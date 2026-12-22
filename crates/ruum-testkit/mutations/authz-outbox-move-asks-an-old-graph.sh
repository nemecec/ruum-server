# A move asks for the share setting of the old place without the last write of its pass (Kimi,
# TREE1-MOVE-1). Security rule: an old answer must not give the editors of the node `share`.
DESCRIPTION="a move asks an old graph"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/let newest = sent\.token\.as_ref\(\)\.or\(newest\);/let newest = newest.filter(|_| false);/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_move_asks_for_the_setting_after_the_last_write -- --exact"
PLACEHOLDER=0
