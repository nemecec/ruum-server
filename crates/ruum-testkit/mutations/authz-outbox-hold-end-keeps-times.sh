# The end of a hold leaves the waiting rows their own times (card TREE-1). Security rule: a move into
# a shared folder must not take effect minutes before the later move out of it.
DESCRIPTION="the rows behind a hold keep their own times when it ends"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/if released \{/if released \&\& held_back != released {/'
TESTS="-p ruum-core --lib authz::outbox::tests::the_end_of_a_hold_makes_the_waiting_rows_due -- --exact"
PLACEHOLDER=0
