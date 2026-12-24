# The Postgres removeMember leaves the grants that wait for the person's verified address (card
# PEOPLE). Security rule: such a grant on a node in the trash must not let the person in again
# after a restore. Needs DATABASE_URL.
DESCRIPTION="the Postgres removeMember keeps what waits for the address"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/and email_verified and trim\(email\) <> \x27\x27/and false/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_a_removal_ends_what_waits_for_the_address -- --exact"
PLACEHOLDER=0
