CARD="DB-CLASSES"
DESCRIPTION="A masked copy retains source values outside its tables"
FILE="crates/ruum-dbengine/src/postgres/copy.rs"
PERL='s/if !matches!\(data, Data::Keep\) \{\n            scrub_outside_the_tables/if matches!(data, Data::SchemaOnly(_)) {\n            scrub_outside_the_tables/'
TESTS="-p ruum-dbengine --lib postgres::tests::hostile_copy::a_whole_masked_copy_contains_neither_source_marker -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
