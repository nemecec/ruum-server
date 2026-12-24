CARD="DB-CLASSES"
DESCRIPTION="A migration leaves PUBLIC grants on tenant data and definer routines"
FILE="crates/ruum-dbengine/src/postgres/session.rs"
PERL='s/raw_sql\(REVOKE_PUBLIC_ACCESS\)/raw_sql(if false { REVOKE_PUBLIC_ACCESS } else { "select 1" })/'
TESTS="-p ruum-dbengine --lib postgres::tests::security::a_migration_removes_public_data_and_definer_grants -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
