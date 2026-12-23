# A purge goes while a node is still below the purged place (Kimi, TREE1-MOVE-SHARE-1). Security rule: the
# setting that keeps the editors of that node from sharing does not go with it.
DESCRIPTION="a purge of an old place gives share"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/&& hold\.moved\.is_empty\(\)\n\s*&& !below_nowhere/\&\& (hold.moved.is_empty() || ends_places(u)) \&\& !below_nowhere/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_purge_of_an_old_place_gives_no_share -- --exact"
PLACEHOLDER=0
