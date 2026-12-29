# A role that goes to another version of the app keeps its name (backlog T508-1).
# Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="a login of the version before gets in after a hand-over"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/\(ident\(&role\.name\), neutral_name\("r_"\)\)/(ident(\&role.name), role.name.clone())/; s/alter role \{name\} rename to \{new\};/select 1 as {new};/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_login_from_before_a_hand_over_is_refused -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
