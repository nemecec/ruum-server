# The end of an app role takes a process of the server without a user for a login (card T-508, review).
# Then each end waits for as long as an autovacuum worker runs, up to its limit for logins.
# Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="the end of an app role waits for an autovacuum worker"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/pg_stat_activity where pid is not null"/pg_stat_activity where usename is not null and pid is not null"/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::an_autovacuum_worker_is_not_a_login_in_progress -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
