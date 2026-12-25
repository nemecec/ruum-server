# The Postgres createInvitation dates an invitation by the clock alone (card INV-ROLE). Rule: an
# invitation that an admin sends after a role change is always a new one, also when the time of the
# change is ahead of the clock. Needs DATABASE_URL.
DESCRIPTION="a new invitation can have a time before a stored role change (Postgres)"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/\(select max\(m\.role_lowered_at\)/(select max(m.role_lowered_at) filter (where false)/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_a_role_lowering_covers_an_invitation_dated_later -- --exact"
PLACEHOLDER=0
