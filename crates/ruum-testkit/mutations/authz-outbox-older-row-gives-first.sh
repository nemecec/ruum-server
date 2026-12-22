# An older waiting row keeps a grant that a newer waiting row limits (card TREE-1). Security rule: the
# older row is due first and would give a member "manages everything" without the refused limit.
DESCRIPTION="an older waiting row gives a right that a newer waiting row limits"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/drop_older_grants\(&mut waiting, &sent\.left\);//'
TESTS="-p ruum-core --lib authz::outbox::tests::an_older_waiting_row_gives_nothing_that_a_newer_one_limits -- --exact"
PLACEHOLDER=0
