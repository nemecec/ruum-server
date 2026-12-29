# The first role of an earlier release changes hands and its second one is not marked (card DB-GATE).
# Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="the second role is lost when the first one gets a new name"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/update ruum_meta\.roles set second = true where role_name = \{derived\};/select {derived};/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_second_role_of_an_earlier_release_keeps_its_place -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
