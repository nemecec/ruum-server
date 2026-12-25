CARD="DB-CLASSES"
DESCRIPTION="A copy whose masking failed stays in the cluster with the rows of its source"
FILE="crates/ruum-dbengine/src/postgres/setup.rs"
PERL='s/for left in \(0\.\.DISCARD_ATTEMPTS\)\.rev\(\)/for left in (0..0u32).rev()/'
TESTS="-p ruum-dbengine --lib postgres::tests::tenant_types::a_failed_masking_leaves_no_entry_point_and_a_second_try_works -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
