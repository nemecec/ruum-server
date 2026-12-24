# A web session binds what waits for an address that the person's provider no longer gives (card
# PEOPLE). Security rule: after a change at the provider, the old address can belong to somebody
# else. Needs DATABASE_URL.
DESCRIPTION="a session binds an address that the person no longer has"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/(async fn address_now\((?:(?!holds_address!).)*u\.deleted_at is null and ",\s*)holds_address!\("u"\)/${1}"u.email_verified"/s'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_an_address_that_changes_meanwhile_decides_nothing -- --exact"
PLACEHOLDER=0
