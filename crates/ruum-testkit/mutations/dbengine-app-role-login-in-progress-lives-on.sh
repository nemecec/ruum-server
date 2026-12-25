# The end of an app role looks only at the sessions that Postgres shows (card T-508). Security rule: a
# login that passed the check of its role before the role lost its login does not outlive the end.
# Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="a login in progress outlives the end of its app role"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/None => pending\.extend\(now\.into_iter\(\)\.map\(\|\(p, _\)\| p\)\),/None => drop(now),/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_login_in_progress_does_not_outlive_the_end_of_its_role -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
