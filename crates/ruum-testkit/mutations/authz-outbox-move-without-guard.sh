# A move behind a refused share setting has no guard (card TREE-1). Security rule: nobody gets
# `share` from a move while the setting that takes it away is missing.
DESCRIPTION="a move behind a refused share setting gives share"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/request\.push\(RelationshipUpdate::Touch\(guard\.clone\(\)\)\);//'
TESTS="-p ruum-core --lib authz::outbox::tests::a_move_behind_a_refused_share_setting_gives_no_share -- --exact"
PLACEHOLDER=0
