# The Postgres removeMember leaves the open invitations to the person's address (card PEOPLE).
# Security rule: the mail in their inbox does not let a removed person in again. Needs
# DATABASE_URL.
DESCRIPTION="the Postgres removeMember keeps the invitations to the address"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/revoke_invitations_to\(&mut tx, t, email\)\.await\?/0/'
TESTS="-p ruum-core --lib tenants::tests::postgres_impl::an_open_invitation_does_not_bring_a_removed_person_back -- --exact"
PLACEHOLDER=0
