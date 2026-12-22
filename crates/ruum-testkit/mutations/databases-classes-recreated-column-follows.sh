# Card SQL-SAFE (deep review 1) mutation: a column made again in a child alone takes the class of the parent.
# Security rule: a column that is dropped and added in a detached child is unconfirmed: it follows the parent only when it came with a new column of the parent.
CARD="SQL-SAFE"
DESCRIPTION="a column made again in a child alone takes the class of the parent"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/ && new_in_parents\(l\)//'
TESTS="-p ruum-core --lib databases::classes::tests::a_column_made_again_in_a_child_does_not_follow -- --exact"
PLACEHOLDER=0
