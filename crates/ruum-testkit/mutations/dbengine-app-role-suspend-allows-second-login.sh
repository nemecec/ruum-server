# app_roles::role_for skips the binding-wide suspension check before making a second role
# (card DBSAFE). Rule: a suspended app role gets no second login.
# Needs the data cluster (RUUM_DBHOST_URL).
CARD="DBSAFE"
DESCRIPTION="app_roles::role_for creates a second login for a suspended app role"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/if states\.iter\(\)\.any\(\|s\| !s\.can_login && !between\(s\)\) \{/if false \&\& states.iter().any(|s| !s.can_login \&\& !between(s)) {/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::suspended_app_role_refuses_new_holder_without_second_login -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
