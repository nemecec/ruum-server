# Card SQL-SAFE (deep review 1, SQL-3) mutation: the query API takes the class of a parent alone.
# Security rule: a read of a parent table returns the rows of its children, so its classes are as strict as theirs (the query API, the public path).
CARD="SQL-SAFE"
DESCRIPTION="the query API takes the class of a parent alone"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/raise_classes\(&mut classes, &above\);//'
TESTS="-p ruum-core --lib databases::classes::tests::an_attached_table_keeps_its_classes_and_tightens_the_parent -- --exact"
PLACEHOLDER=0
