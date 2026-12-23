# A late row takes effect and the later rows keep their own times (review of card TREE-1). Security
# rule: a grant on a folder must not come minutes before the later move out of that folder.
DESCRIPTION="the rows after a late row keep their own times"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/woke \|= p\.tried \&\& sent\.progress;//'
TESTS="-p ruum-core --lib authz::outbox::tests::a_late_row_takes_the_later_rows_with_it -- --exact"
PLACEHOLDER=0
