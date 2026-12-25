CARD="DB-CLASSES"
DESCRIPTION="A right that another role gave to PUBLIC survives the next migration"
FILE="crates/ruum-dbengine/src/postgres/session.rs"
PERL='s/where is_grantable and grantee/where false and grantee/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_migration_takes_what_another_role_gave_to_public -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
