# The old place of a node goes although it keeps the editors from sharing (Kimi, TREE1-RC-2). Security
# rule: nobody gets `share` because a restriction went with the old place.
DESCRIPTION="the old place of a move goes with its share setting"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/\.check\(&anybody, "editors_cannot_share"/.check(\&anybody, "manage"/'
TESTS="-p ruum-core --lib nodes::conformance::races::a_move_out_goes_when_every_share_setting_is_refused -- --exact"
PLACEHOLDER=0
