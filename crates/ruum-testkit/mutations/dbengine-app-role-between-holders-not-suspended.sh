# The suspension of a binding leaves out a role that a crash left between two holders (card
# DBSAFE). Rule: a suspended app role gets no login. Needs the data cluster (RUUM_DBHOST_URL).
CARD="DBSAFE"
DESCRIPTION="a role between two holders is not suspended"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/if s\.hold\(\)\.is_some_and\(\|\(h, _\)\| h == NOBODY\) \{/if false \&\& s.hold().is_some_and(|(h, _)| h == NOBODY) {/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_role_between_two_holders_is_suspended_too -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
