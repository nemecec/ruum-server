# A move does not ask if an old place is purged (Kimi, TREE1-MOVE-SHARE-1). Security rule: a move above it
# does not take the setting away that keeps the editors of a node from sharing.
DESCRIPTION="a move above a purged old place gives share"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/\|\| !all_exist\(&mut \*conn, tenant, &hold\.left\)\.await\?//'
TESTS="-p ruum-core --lib nodes::conformance::races::a_move_above_a_purged_old_place_gives_no_share -- --exact"
PLACEHOLDER=0
