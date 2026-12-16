# Security rule: an app role has CONNECT only on its own database (decision 0006-3, STEP3 rule 2)
# (card D-5; backlog T-269). A restore in place makes the database again and grants CONNECT to
# its app roles; the mutation grants it to PUBLIC too, so an app role of another database could
# log in. Needs the data cluster (RUUM_DBHOST_URL; DBHOST_CHECK_CONTAINER for the superuser).
DESCRIPTION="a restore in place grants CONNECT to PUBLIC"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/("grant connect to the app roles",\n\s*format!\(\n\s*)"grant connect on database \{\} to \{\}",/${1}"grant connect on database {} to public, {}",/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_restore_in_place_keeps_the_app_roles_of_now -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
