# A release does not hold the lock of the space for long (card ALWAYSON2, review).
DESCRIPTION="the writes of a counted release wait as long as every other one"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/wait_for_locks\(&mut tx, RELEASE_WRITE_WAIT\)\.await\?;/sqlx::query("set local lock_timeout to default").execute(&mut *tx).await?;/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::postgres_a_counted_release_waits_shortly_and_first_for_the_space -- --exact"
PLACEHOLDER=0
