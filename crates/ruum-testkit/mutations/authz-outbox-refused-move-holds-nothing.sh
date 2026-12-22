# A refused move holds nothing (Kimi, TREE1-MOVE-SHARE-1). Security rule: nobody gets a right by the old
# place of a node that Postgres has elsewhere.
DESCRIPTION="a refused move holds no grant and no share setting"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/self\.roles \|\| !self\.share\.is_empty\(\) \|\| !self\.moved\.is_empty\(\)/self.roles || !self.share.is_empty()/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_refused_move_gives_nothing_at_the_old_place -- --exact"
PLACEHOLDER=0
