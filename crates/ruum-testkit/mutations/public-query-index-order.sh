# Card CORE-3 (T-258, part 3) mutation: a public query reads its rows in the order of an index, so
# an index on a hidden column gives the rows in the order of the hidden values.
# Security rule: the order of the rows of a public query tells nothing about a hidden column.
# Needs RUUM_DBHOST_URL (eval "$(scripts/dev.sh env)").
CARD="CORE-3"
DESCRIPTION="public queries read rows in the order of a hidden column's index"
FILE="crates/ruum-dbengine/src/postgres/session.rs"
PERL='s/set local enable_indexscan = off; set local enable_indexonlyscan = off/select 1/'
TESTS="-p ruum-dbengine --lib postgres::tests::security::without_index_order_the_rows_do_not_tell_a_hidden_value -- --exact"
PLACEHOLDER=0
