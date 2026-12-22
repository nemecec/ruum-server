# Card SQL-SAFE (deep review 1, SQL-3) mutation: an attached table takes the class of its new parent.
# Security rule: a table that existed before it was attached keeps its own classes; only a column born in a child follows the parent.
CARD="SQL-SAFE"
DESCRIPTION="an attached table takes the class of its new parent"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/existing\[\*j\]\.follows_parent\s+&& existing\[\*j\]\.parents == l\.parents/true/'
TESTS="-p ruum-core --lib databases::classes::tests::an_attached_table_keeps_its_classes_and_tightens_the_parent -- --exact"
PLACEHOLDER=0
