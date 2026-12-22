# Moves wait behind a refused content role (Kimi, TREE1-OUTBOX-2). Security rule: a move out of a
# shared folder does not wait for the repair of another row.
DESCRIPTION="a move out waits behind a hold"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/Stage::Parent => hold\.share\.is_empty\(\) \|\| is_move\(u\),/Stage::Parent => false,/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_move_out_goes_behind_a_refused_role -- --exact"
PLACEHOLDER=0
