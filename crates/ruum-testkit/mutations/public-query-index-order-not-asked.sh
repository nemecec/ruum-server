# Card CORE-3 (T-258, part 3) mutation: `query_public` never asks the engine for rows without index
# order, so an index on a hidden column gives a visitor the rows in the order of the hidden values.
# Security rule: the order of the rows of a public query tells nothing about a hidden column.
# Needs RUUM_DBHOST_URL (eval "$(scripts/dev.sh env)").
CARD="CORE-3"
DESCRIPTION="the public query path runs with index order although a column is hidden"
FILE="crates/ruum-core/src/databases/query/public.rs"
PERL='s/let ran = if hides \{/let ran = if hides \&\& false {/'
TESTS="-p ruum-core --lib databases::query::postgres_mask::engine_tests::a_public_answer_never_has_the_row_order_of_a_hidden_column -- --exact"
PLACEHOLDER=0
