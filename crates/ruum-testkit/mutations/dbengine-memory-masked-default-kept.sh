CARD="DB-CLASSES"
DESCRIPTION="a masked memory copy retains a protected default in its table definition"
FILE="crates/ruum-dbengine/src/memory/mask.rs"
PERL='s/if has_default \{/if has_default \&\& false {/'
TESTS="-p ruum-dbengine --lib memory::tests::a_masked_memory_copy_refuses_a_protected_column_default -- --exact"
PLACEHOLDER=0
