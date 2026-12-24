# Card DATA-STG. Security rule: a closed database is opened only when its mark says that it is a restore point (backlog D5-13). Needs the data cluster (RUUM_DBHOST_URL).
DESCRIPTION="a role is stripped out of a live database that its own drain closed"
FILE="crates/ruum-dbengine/src/postgres/app_roles.rs"
PERL='s/if opened && !restore_point \{/if opened \&\& !restore_point \&\& false {/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_strip_never_opens_a_live_database_that_is_closed -- --exact"
ENV=RUUM_DBENGINE_REQUIRE_POSTGRES=1
PLACEHOLDER=0
