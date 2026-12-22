# Card PRIV-1 (PV-10, reviews). Security rule: the columns of a function in FROM are not those of a table
# with the same name.
DESCRIPTION="a function in FROM is read as the table of its alias"
FILE="crates/ruum-core/src/databases/query/postgres_mask.rs"
PERL='s/\|\| function_in_from\(&ts, fold\)/|| (false \&\& function_in_from(\&ts, fold))/'
TESTS="-p ruum-core --lib databases::query::postgres_mask::view_tests"
PLACEHOLDER=0
