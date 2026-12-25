CARD="DB-CLASSES"
DESCRIPTION="A memory copy retains the source secret in its logical dump"
FILE="crates/ruum-dbengine/src/memory/mask.rs"
PERL='s/SET \{c\} = NULL WHERE \{c\} IS NOT NULL/SET {c} = NULL WHERE 0/'
TESTS="-p ruum-dbengine --lib memory::tests::a_masked_copy_masks_the_rows -- --exact"
PLACEHOLDER=0
