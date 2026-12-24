# The mark of a dropped database takes the place of the holder and the order of a password (card
# DB-RENEW, Kimi's independent review, finding 1).
DESCRIPTION="after a failed drop of its database a release cuts off the version before it"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/(mark\(&role\.name, &marked\()rest(, Some\(database\)\)\))/$1rest.split(HOLDER).next().unwrap_or_default()$2/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_failed_drop_keeps_who_holds_the_passwords -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
