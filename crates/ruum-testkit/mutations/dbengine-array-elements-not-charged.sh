# Card SQL-SAFE (deep review 1, SQL-2) mutation: the elements of an array are decoded without a charge.
# Security rule: a row that is small on the wire and large in memory never fills the memory of the server: each value is charged before it is made.
CARD="SQL-SAFE"
DESCRIPTION="the elements of an array are decoded without a charge"
FILE="crates/ruum-dbengine/src/postgres/values.rs"
PERL='s/budget\.charge\(\(total as u64\)\.saturating_mul\(VALUE_COST\)\)\?;//'
TESTS="-p ruum-dbengine --lib postgres::values::tests::a_cell_is_charged_before_it_is_made -- --exact"
PLACEHOLDER=0
