CARD="DB-CLASSES"
DESCRIPTION="A migration leaves the rights of PUBLIC on tenant data and definer routines"
FILE="crates/ruum-dbengine/src/postgres/session.rs"
PERL='s/match close_to_public\(lease\.conn\(\), state, apps\)\.await/match Ok::<Vec<String>, EngineError>(Vec::new())/'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_migration_closes_the_schema_to_public_and_the_app_goes_on -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
