# A late try does not look at later moves that nobody tried yet (Kimi, TREE1-RELATED-MOVE-1). Security
# rule: a folder does not come to a shared place with an item that a committed move took out.
DESCRIPTION="a late try does not wait for a committed move"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/if pending\[i\]\.tried \{\n(\s*)let new/if pending[i].tried \&\& pending.is_empty() {\n$1let new/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_late_try_waits_for_moves_that_were_never_tried -- --exact"
PLACEHOLDER=0
