# Card SQL-SAFE (deep review 1) mutation: the first rows of a copy or restore let an attached table follow its parent.
# Security rule: a copy and a restore into a new database never let a table that was attached later take the class of its parent.
CARD="SQL-SAFE"
DESCRIPTION="the first rows of a copy or restore let an attached table follow its parent"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/r\.follows_parent &= following\.contains\(&r\.column\);//'
TESTS="-p ruum-core --lib databases::classes::tests::a_copy_keeps_its_marks_and_a_restore_starts_without_any -- --exact"
PLACEHOLDER=0
