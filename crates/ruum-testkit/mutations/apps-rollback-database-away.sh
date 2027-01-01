DESCRIPTION="an automatic rollback goes on although a database of the app gives no answer"
FILE="crates/ruum-core/src/databases/mod.rs"
PERL='s/if let Err\(e\) = engine\.answers\(&row\.database_ref\(\), within\)\.await \{/if let (false, Err(e)) = (true, engine.answers(&row.database_ref(), within).await) {/'
TESTS="-p ruum-core --lib apps::deployments::migrations_tests::automatic_rollback::a_database_that_does_not_answer_stops_the_release -- --exact"
PLACEHOLDER=0
