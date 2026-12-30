# The Postgres identity store does not start a first sign-in again after a unique violation.
# Rule: when another account gets the address while a first sign-in runs, the sign-in starts again
# and links to the account that holds the address now.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres upsert_from_login does not try again after 23505"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/attempt < 2 && db_code/attempt < 0 \&\& db_code/'
TESTS="-p ruum-core --lib identity::tests::postgres_a_first_sign_in_starts_again_and_finds_the_holder"
PLACEHOLDER=0
