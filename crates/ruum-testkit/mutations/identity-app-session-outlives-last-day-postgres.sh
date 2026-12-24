# An app session (and each other read that depends on a session) goes on after the last day of its
# platform session (card MAIL-1, Kimi finding 1). Needs DATABASE_URL.
DESCRIPTION="the Postgres rule of a live session has no last day"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/ and s\.created_at > now\(\) - interval .90 days.//'
TESTS="-p ruum-core --lib identity::tests::postgres_nothing_outlives_the_last_day_of_its_session -- --exact"
PLACEHOLDER=0
