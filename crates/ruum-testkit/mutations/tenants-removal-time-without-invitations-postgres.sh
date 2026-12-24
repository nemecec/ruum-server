# The time of a removal does not cover an open invitation that a server with a clock ahead made
# (card PEOPLE). Security rule: an invitation of before a removal never lets the person in again.
# Needs DATABASE_URL.
DESCRIPTION="an invitation of before a removal, dated later, works in Postgres"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/\(select max\(created_at\) from invitations where/(select max(created_at) filter (where false) from invitations where/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_a_removal_covers_an_invitation_dated_later -- --exact"
PLACEHOLDER=0
