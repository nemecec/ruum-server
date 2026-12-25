CARD="DB-CLASSES"
DESCRIPTION="A migration that was rolled back at its commit takes rights from the old schema"
FILE="crates/ruum-dbengine/src/postgres/session.rs"
PERL='s/ && !rolled_back\(&e\)//'
TESTS="-p ruum-dbengine --lib postgres::tests::app_roles::a_migration_that_is_refused_at_the_commit_takes_nothing -- --exact"
ENV="RUUM_DBENGINE_REQUIRE_POSTGRES=1"
PLACEHOLDER=0
