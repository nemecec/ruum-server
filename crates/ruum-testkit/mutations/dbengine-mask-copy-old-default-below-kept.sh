# A masked copy keeps the old default of a secret column in the partitions of its table (card DB-GATE).
# Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="a masked copy keeps an old default below the table of the plan"
FILE="crates/ruum-dbengine/src/postgres/copy.rs"
PERL='s/join counted on counted\.rel = i\.inhparent\)/join counted on false)/'
TESTS="-p ruum-dbengine --lib postgres::tests::hostile_copy::a_masked_copy_keeps_no_old_default_below_a_secret_column -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
