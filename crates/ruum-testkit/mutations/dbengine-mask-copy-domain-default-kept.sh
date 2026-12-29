# A masked copy keeps the default of the domain of a secret column (backlog T-585).
# Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="the default of a domain of a secret column is in a masked copy"
FILE="crates/ruum-dbengine/src/postgres/copy.rs"
PERL='s/drop_domain_defaults\(conn, plan\)\.await\?;/();/'
TESTS="-p ruum-dbengine --lib postgres::tests::hostile_copy::a_masked_copy_keeps_no_old_default_of_a_secret_column -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
