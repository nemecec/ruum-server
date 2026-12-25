CARD="DB-CLASSES"
DESCRIPTION="A migration whose commit gives no answer leaves a right of PUBLIC"
FILE="crates/ruum-dbengine/src/postgres/session.rs"
PERL='s/\n +close_late\(engine, state, apps\)\.await;//'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_grant_of_a_trigger_that_was_put_off_does_not_outlive_the_migration -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
