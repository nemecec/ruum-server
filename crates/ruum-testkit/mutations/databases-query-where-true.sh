# DELETE ... WHERE true counts as a condition (card A2W, review).
# Security rule: a DELETE or UPDATE of every row asks a person.
DESCRIPTION="WHERE true runs without an approval"
FILE="crates/ruum-core/src/databases/query/postgres_mask.rs"
PERL='s/!takes_every_row\(&ts\[w \+ 1..stop\], &target, is_column\)/{ let _ = (stop, &target); true }/'
TESTS="-p ruum-core --lib databases::query::postgres_mask::tests::destructive_statements_are_found -- --exact"
PLACEHOLDER=0
