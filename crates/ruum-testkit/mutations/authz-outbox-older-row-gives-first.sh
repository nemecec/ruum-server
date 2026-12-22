# An older row that is due does not look at the refused limits of later rows (card TREE-1). Security
# rule: it must not give a right that a later row limits.
DESCRIPTION="an older waiting row gives a right that a newer waiting row limits"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/let held = Hold::of_waiting\(&waiting\)\.and\(later\);/let held = Hold::of_waiting(\&waiting);/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_later_refused_limit_holds_an_older_grant -- --exact"
PLACEHOLDER=0
