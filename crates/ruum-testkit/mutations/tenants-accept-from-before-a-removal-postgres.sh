# The Postgres acceptInvitation takes an invitation of before the person's last removal (card
# PEOPLE). Security rule: a token to another address does not let a removed person in again. Needs
# DATABASE_URL.
DESCRIPTION="an invitation of before a removal works in Postgres"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/\.is_some_and\(\|left\| inv\.created_at <= left\)/.is_some_and(|left| false \&\& inv.created_at <= left)/'
TESTS="-p ruum-core --lib tenants::tests::postgres_impl::an_open_invitation_does_not_bring_a_removed_person_back -- --exact"
PLACEHOLDER=0
