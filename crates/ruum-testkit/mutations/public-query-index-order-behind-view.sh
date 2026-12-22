# Card CORE-3 (T-258, part 3) mutation: only the tables that the statement names count for the
# row-order rule, so a hidden column of the unlisted table behind a listed view shows its order.
# Security rule: the order of the rows of a public query tells nothing about a hidden column.
# Needs RUUM_DBHOST_URL (eval "$(scripts/dev.sh env)").
CARD="CORE-3"
DESCRIPTION="a hidden column behind a listed view does not count for the row-order rule"
FILE="crates/ruum-core/src/databases/query/public.rs"
PERL='s/let hides = classes\s*\.table_names\(\)\s*\.chain\((ast_outcome\.referenced_tables\.iter\(\)\.map\(String::as_str\))\)/let hides = $1/'
TESTS="-p ruum-core --lib databases::query::postgres_mask::engine_tests::a_public_answer_never_has_the_row_order_of_a_hidden_column -- --exact"
PLACEHOLDER=0
