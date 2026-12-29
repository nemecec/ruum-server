# A second role of an earlier release loses its place when it changes hands itself (card DB-GATE).
# Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="the second role of a binding becomes a first role with its new name"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/, second = \{second\} where role_name = \{old\}/ where role_name = {old}/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_second_role_of_an_earlier_release_keeps_its_place -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
