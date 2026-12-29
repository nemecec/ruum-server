# The second role of a binding is known by its first name only (backlog T508-1).
# Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="the second role of a binding becomes a role of its own after a hand-over"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/second: seconds\.contains\(&r\.role_name\)/second: seconds.is_empty() \&\& false/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_login_from_before_a_hand_over_is_refused -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
