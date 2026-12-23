# A role that goes to another version of the app keeps its login meanwhile (card DB-RENEW, Kimi
# review 2, finding 2). Security rule: an old version that sets its own password does not come back.
DESCRIPTION="a role keeps its login while it changes hands"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/alter role \{name\} nologin password null/alter role {name} login password null/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_role_changes_hands_without_the_old_holder -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
