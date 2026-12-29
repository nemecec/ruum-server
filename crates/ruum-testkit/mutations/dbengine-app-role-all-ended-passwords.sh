# The repair looks at an ended password only while another one works (backlog T-621).
# Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="two roles keep their sessions when both passwords ended"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/(let states = role_states\(engine, names\)\.await\?;)(\s*for ended in)/$1 if states.len() == 2 \&\& !states.iter().any(|s| s.in_use) { return Ok(()); }$2/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::no_session_outlives_the_last_password_of_a_binding -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
