# A table that is made again with the same names ends the class that a renamed secret kept (A2W-2).
DESCRIPTION="a table that was made again loses a kept secret"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/(if existing\[\*j\]\.is_live\(\) => \{\s+)existing\[\*j\]\.retained_secret/$1l.identity.is_none() \&\& existing[*j].retained_secret/'
TESTS="-p ruum-core --lib databases::classes::tests::memory_store_conforms"
PLACEHOLDER=0
