# The Postgres stores take a verified address of the past for the address of the person (card
# PEOPLE; Kimi PEOPLE-2 and PEOPLE-3). Security rule: after a change at the provider, the old
# address can belong to somebody else. Needs DATABASE_URL.
DESCRIPTION="a Postgres address of the past still decides about rights"
FILE="crates/ruum-core/src/identity/mod.rs"
PERL='s/\.email !~ \x27\\\\s\x27 and exists \(/.email !~ \x27\\\\s\x27 or exists (/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_an_address_of_the_past_decides_nothing -- --exact"
PLACEHOLDER=0
