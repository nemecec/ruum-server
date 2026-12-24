# A web session binds what waits for an address that the person's provider no longer gives (card
# PEOPLE). Security rule: after a change at the provider, the old address can belong to somebody
# else. Needs DATABASE_URL.
DESCRIPTION="a session binds an address that the person no longer has"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/u\.email_verified and exists \(select 1 from identities i/u.email_verified or exists (select 1 from identities i/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_only_the_same_verified_address_binds -- --exact"
PLACEHOLDER=0
