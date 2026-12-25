CARD="DB-CLASSES"
DESCRIPTION="A source-key wrapper also answers outside the masking transaction"
FILE="crates/ruum-dbengine/src/postgres/copy.rs"
PERL='s/when pg_catalog\.pg_current_xact_id_if_assigned\(\)/when true or pg_catalog.pg_current_xact_id_if_assigned()/'
TESTS="-p ruum-dbengine --lib postgres::tests::tenant_types::copy_entry_points_only_work_in_the_masking_transaction -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
