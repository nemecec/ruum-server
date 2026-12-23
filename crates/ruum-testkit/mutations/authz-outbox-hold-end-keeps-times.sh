# The end of a hold leaves the waiting rows their own times (card TREE-1). Security rule: rows that
# waited take effect in their order, not by the times of their tries.
DESCRIPTION="the rows behind a hold keep their own times when it ends"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/woke \|= held && !now;//; s/woke \|= held && !Hold::of\(&pending\)\.any\(\);//'
TESTS="-p ruum-core --lib authz::outbox::tests::the_end_of_a_hold_makes_the_waiting_rows_due -- --exact"
PLACEHOLDER=0
