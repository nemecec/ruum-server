# A refused row keeps the updates that a later row replaced (card TREE-1). Security rule: the late
# try of an old row never brings back a right that a later row revoked.
DESCRIPTION="a late try of a refused row brings back a revoked right"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/settle\(&mut pending\);//g'
TESTS="-p ruum-core --lib authz::outbox::tests::a_late_try_never_brings_back_a_revoked_right -- --exact"
PLACEHOLDER=0
