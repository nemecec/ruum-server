# Card SQL-SAFE (deep review 1) mutation: a reset gives a secret column of a partition the class of the parent.
# Security rule: a column that lost a confirmation as personal or secret waits for a person: a confirmation of the parent alone does not show its values.
CARD="SQL-SAFE"
DESCRIPTION="a reset gives a secret column of a partition the class of the parent"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/&& reset_of\.is_none_or\(\|old\| follows_after_reset\(old, manifest\)\)//'
TESTS="-p ruum-core --lib databases::classes::tests::a_reset_never_gives_a_stricter_column_the_class_of_its_parent -- --exact"
PLACEHOLDER=0
