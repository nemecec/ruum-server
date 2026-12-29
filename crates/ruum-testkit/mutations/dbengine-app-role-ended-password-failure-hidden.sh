# Sessions on an ended password that do not end are no error of the repair (backlog T508-1).
# Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="the repair hides sessions of an ended password that did not end"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/(std::slice::from_ref\(&ended\.name\), None\)\.await \{\s*)left\.get_or_insert\(e\);/$1let _ = (e, &mut *left);/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::sessions_that_do_not_end_fail_the_repair -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
