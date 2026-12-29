# A masked or schema-only copy keeps the defaults on the columns of views (card DB-GATE).
# Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="a copy keeps the default of a view column"
FILE="crates/ruum-dbengine/src/postgres/copy.rs"
PERL='s/drop_view_defaults\(&mut conn\)\.await\?;//'
TESTS="-p ruum-dbengine --lib postgres::tests::hostile_copy::a_copy_keeps_no_default_of_a_view_column -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
