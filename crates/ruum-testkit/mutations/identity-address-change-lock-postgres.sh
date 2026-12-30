# The Postgres identity store changes the address of an identity without locking the user row.
# Security rule: an address change and a link of the same account go one after the other: both lock
# the user row first.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres upsert_from_login drops 'for no key update' on the user row of a known identity"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/select 1 from users where id = \$1 and deleted_at is null for no key update/select 1 from users where id = \$1 and deleted_at is null/'
TESTS="-p ruum-core --lib identity::tests::postgres_an_address_change_waits_for_the_user_row"
PLACEHOLDER=0
