CARD="DB-CLASSES"
DESCRIPTION="A computed column keeps its class when a table name stands for another table"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/\(name_moved && computed && /(false \&\& name_moved \&\& computed \&\& /'
TESTS="-p ruum-core --lib databases::classes::tests::a_name_that_moved_resets_the_computed_columns -- --exact"
PLACEHOLDER=0
