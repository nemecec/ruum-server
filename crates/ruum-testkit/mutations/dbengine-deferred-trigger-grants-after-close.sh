CARD="DB-CLASSES"
DESCRIPTION="A deferred trigger of a migration grants to PUBLIC after the rights were taken away"
FILE="crates/ruum-dbengine/src/postgres/session.rs"
PERL='s/"set constraints all immediate; \\/"\\/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_grant_of_a_deferred_trigger_does_not_outlive_the_migration -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
