# A masked copy keeps the default that a secret column once had (backlog T-585).
# Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="a masked copy keeps an old default of a secret column"
FILE="crates/ruum-dbengine/src/postgres/copy.rs"
PERL='s/clear_missing_values\(conn, Some\(&secret\)\)\.await\?;/let _ = \&secret;/'
TESTS="-p ruum-dbengine --lib postgres::tests::hostile_copy::a_masked_copy_keeps_no_old_default_of_a_secret_column -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
