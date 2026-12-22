# Card SQL-SAFE (deep review 1, SQL-3) mutation: a reset forgets a class that only the manifest made stricter.
# Security rule: the class of a column is the stricter of the store and the manifest, also when a reset decides whether a column of a child follows its parent.
CARD="SQL-SAFE"
DESCRIPTION="a reset forgets a class that only the manifest made stricter"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/confirmed\.stricter\(in_manifest\) == DataClass::Normal/confirmed.stricter(DataClass::Normal) == DataClass::Normal/'
TESTS="-p ruum-core --lib databases::classes::tests::memory_store_conforms -- --exact"
PLACEHOLDER=0
