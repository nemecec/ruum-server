# A later row that takes over a refused limit is not marked as tried (Kimi, TREE1-HOLD-1). Security rule:
# the rows between must not give what the limit takes away.
DESCRIPTION="a refused limit that moved to a later row holds nothing"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/case when \$4 then greatest\(attempts, 1\) else attempts end/case when \$4 then attempts else attempts end/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_limit_that_moved_to_a_later_row_still_holds -- --exact"
PLACEHOLDER=0
