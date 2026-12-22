# Card SQL-SAFE (deep review 1, SQL-3) mutation: a class that a person writes in the manifest during a reset goes before a sync has seen it.
# Security rule: a personal or secret key of a column that follows its parent ends the following before the key is removed.
CARD="SQL-SAFE"
DESCRIPTION="a class written in the manifest during a reset goes before a sync has seen it"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/&& !written_since/&& (!written_since || true)/'
TESTS="-p ruum-core --lib databases::classes::tests::a_class_written_after_a_reset_ends_the_following -- --exact"
PLACEHOLDER=0
