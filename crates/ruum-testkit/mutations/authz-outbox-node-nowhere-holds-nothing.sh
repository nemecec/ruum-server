# A node that left its old place holds nothing (Kimi, TREE1-DETACH-SHARE-1). Security rule: its share setting
# does not end before the node is at its new place.
DESCRIPTION="a node without a place loses its share setting"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/ \|\| !self\.nowhere\.is_empty\(\)//'
TESTS="-p ruum-core --lib authz::outbox::tests::a_node_without_a_place_keeps_its_share_setting -- --exact"
PLACEHOLDER=0
