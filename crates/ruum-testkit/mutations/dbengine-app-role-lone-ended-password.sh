# The repair looks at an ended password only when the binding has two roles (backlog T-621).
# Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="a lone role keeps its sessions after its password"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/(let states = role_states\(engine, names\)\.await\?;)(\s*for ended in)/$1 if states.len() < 2 { return Ok(()); }$2/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::no_session_outlives_the_last_password_of_a_binding -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
