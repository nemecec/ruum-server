CARD="DB-CLASSES"
DESCRIPTION="A trigger that was put off to the commit of a migration grants to PUBLIC"
FILE="crates/ruum-dbengine/src/postgres/session.rs"
PERL='s/match close_after_commit\(engine, lease\.conn\(\), state, apps\)\.await/match Ok::<Vec<String>, EngineError>(Vec::new())/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_grant_of_a_trigger_that_was_put_off_does_not_outlive_the_migration -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
