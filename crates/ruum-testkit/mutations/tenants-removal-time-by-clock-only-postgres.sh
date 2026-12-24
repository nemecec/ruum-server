# The time of a removal does not cover grants that a server with a clock ahead made (card PEOPLE;
# Kimi PEOPLE-R4-1). Security rule: what waited before a removal never binds to the removed
# person. Needs DATABASE_URL.
DESCRIPTION="a grant of before a removal, dated later, binds in Postgres"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/\(select max\(created_at\) from grants/(select max(created_at) filter (where false) from grants/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_an_address_of_the_past_decides_nothing -- --exact"
PLACEHOLDER=0
