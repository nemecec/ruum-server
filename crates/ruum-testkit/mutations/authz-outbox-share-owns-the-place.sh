# A change of the share setting takes the place of the node over (Kimi, TREE1-SETTLE-1). Security rule:
# an old place does not come back after a later move, because a row after it says nothing of the place.
DESCRIPTION="a share setting owns an old move"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/\("node", "parent"\) => Key::Place/("node", "parent" | SHARE_OFF | "editors_share_on") => Key::Place/; s/r ->> .relation. = .parent. \\\n/r ->> \x27relation\x27 in (\x27parent\x27, \x27editors_share_off\x27, \x27editors_share_on\x27) \\\n/; s/key if stated\.contains\(&key\) =>/key if stated.contains(\&key) \&\& newer.iter().any(|n| n.relationship().relation == u.relationship().relation) =>/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_share_setting_never_owns_a_move -- --exact"
PLACEHOLDER=0
