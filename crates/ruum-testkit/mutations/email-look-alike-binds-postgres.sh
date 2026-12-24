# Postgres compares addresses with the Unicode case rules only (card PEOPLE): the Kelvin sign is a
# `k`. Security rule: rights that wait for an address go to that address, never to a look-alike.
# Needs DATABASE_URL.
DESCRIPTION="a look-alike address binds in Postgres"
FILE="crates/ruum-core/src/identity/mod.rs"
PERL='s/ collate \\"C\\"//g'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_only_the_same_verified_address_binds -- --exact"
PLACEHOLDER=0
