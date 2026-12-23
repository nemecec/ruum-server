# The start of a new version sets its password on the role that the old version still uses (card
# DB-RENEW).
DESCRIPTION="a release takes the database password of the version before it"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/role_for\(engine, &state, role\.database\(\), &rows, h\)\.await\?/{ let _ = (h, role_for(engine, \&state, role.database(), \&rows, h)); Picked { row: first.clone(), emptied: false, newest: 0 } }/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::two_versions_of_an_app_keep_a_password_each -- --exact"
ENV=RUUM_DBENGINE_REQUIRE_POSTGRES=1
PLACEHOLDER=0
