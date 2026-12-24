# The Postgres binds take what waited before the person's last removal (card PEOPLE; Kimi
# PEOPLE-R3-1). Security rule: when an address of the past comes back to a removed person, the
# rights of before stay ended. Needs DATABASE_URL.
DESCRIPTION="a grant of before a removal binds in Postgres"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/select updated_at from principal_names where/select updated_at from principal_names where false and/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_an_address_of_the_past_decides_nothing -- --exact"
PLACEHOLDER=0
