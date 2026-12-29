# A copy keeps the default of a domain that no column uses (backlog T-585).
# Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="the default of a domain of a column that is gone is in a copy"
FILE="crates/ruum-dbengine/src/postgres/copy.rs"
PERL='s/(and not used\.planned\s+and not exists \(select 1 from used u where u\.oid = t\.oid and u\.planned\)\))/$1 and exists (select 1 from used where used.oid = t.oid)/'
TESTS="-p ruum-dbengine --lib postgres::tests::hostile_copy::a_copy_keeps_no_old_default_of_a_secret_column -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
