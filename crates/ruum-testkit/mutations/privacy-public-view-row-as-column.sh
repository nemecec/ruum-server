# Card PRIV-1 (PV-10, Kimi finding 2). Security rule: the name of a table in an expression of a view
# is its whole row, also when a column has the same name.
DESCRIPTION="a whole row in a published view counts as the column of the same name"
FILE="crates/ruum-core/src/databases/query/postgres_mask.rs"
PERL='s/is_some_and\(\|t\| self\.row_tables\.contains\(&t\)\)/is_some_and(|t| false \&\& self.row_tables.contains(\&t))/'
TESTS="-p ruum-core --lib databases::query::postgres_mask::view_tests::a_view_column_computed_from_a_restricted_one_is_restricted_for_the_public -- --exact"
PLACEHOLDER=0
