# What an old row gives goes to the newest one as it is (Kimi, TREE1-SETTLE-1). Security rule: the place
# or the role of an old row does not come back after the row between has ended it.
DESCRIPTION="an old place or role comes back with the newest one"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/key if stated\.contains\(&key\) =>/key if stated.contains(\&key) \&\& stated.is_empty() =>/'
TESTS="-p ruum-core --lib authz::outbox::tests::a_row_between_leaves_nothing_of_an_older_one -- --exact"
PLACEHOLDER=0
