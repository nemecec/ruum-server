# A person's class does not end the class that a renamed secret kept (card A2W-2).
DESCRIPTION="a confirmation leaves a renamed secret as it was"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/            row\.retained_secret = false;\n            row\.confirmed = Some/            row.confirmed = Some/'
TESTS="-p ruum-core --lib databases::classes::tests::memory_store_conforms"
PLACEHOLDER=0
