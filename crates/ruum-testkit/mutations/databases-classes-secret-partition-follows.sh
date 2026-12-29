# One confirmation of the parent ends the class of a renamed partition too (card A2W-2).
DESCRIPTION="a partition keeps a secret class of its own over a rename, although it follows its parent"
FILE="crates/ruum-core/src/databases/classes/mod.rs"
PERL='s/ && !follows\(l, m\)\)/)/'
TESTS="-p ruum-core --lib databases::classes::tests::memory_store_conforms"
PLACEHOLDER=0
