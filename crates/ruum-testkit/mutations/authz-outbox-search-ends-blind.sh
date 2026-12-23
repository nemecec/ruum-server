# A late try is sent although the later rows were not found (card TREE-1). Security rule: a later row
# can have taken away what the old one gives.
DESCRIPTION="a late try is sent without the later rows"
FILE="crates/ruum-core/src/authz/outbox.rs"
PERL='s/ \|\| \(blind \&\& p\.tried\)//'
TESTS="-p ruum-core --lib authz::outbox::tests::a_long_search_for_later_rows_ends -- --exact"
PLACEHOLDER=0
