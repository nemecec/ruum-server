# Card DATA-STG. Security rule: a deleted database leaves none of its roles on the cluster, whatever another tenant's database grants them (backlog D5-13, S-88). Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="drop_database does not mark the platform roles, so a grant of another database keeps them"
FILE="crates/ruum-dbengine/src/postgres/copy.rs"
PERL='s/mark_for_drop\(engine, &state\.name, tenant, &apps, &state\.meta\.roles\)/mark_for_drop(engine, \&state.name, tenant, \&apps, \&[])/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::another_database_cannot_keep_the_platform_roles -- --exact"
ENV=RUUM_DBENGINE_REQUIRE_POSTGRES=1
PLACEHOLDER=0
