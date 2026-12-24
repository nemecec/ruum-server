# A bind does not look again, under the limit lock, whether the person still holds the address
# (card PEOPLE; Kimi PEOPLE-R5-1). Security rule: what waits for an address goes to who holds it
# now. Needs DATABASE_URL.
DESCRIPTION="a Postgres bind uses the address of before its wait"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/if !address_now\(&mut tx, user\)\s*\.await\?\s*\.is_some_and\(\|a\| same_email\(&a, email\)\)/if false/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_an_address_that_changes_meanwhile_decides_nothing -- --exact"
PLACEHOLDER=0
