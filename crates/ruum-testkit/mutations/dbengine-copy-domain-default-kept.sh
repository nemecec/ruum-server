# A copy keeps the default of the domain of a secret column (backlog T-585).
# Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="the default of a domain of a secret column is in a copy"
FILE="crates/ruum-dbengine/src/postgres/copy.rs"
PERL='s/exists \(select 1 from rows from \(unnest\(\$1::text\[\]\), unnest\(\$2::text\[\]\)\) as m\(t, c\)\s+where a\.attrelid = to_regclass\(m\.t\) and a\.attname = m\.c\)/false/'
TESTS="-p ruum-dbengine --lib postgres::tests::hostile_copy::a_copy_keeps_no_old_default_of_a_secret_column -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
