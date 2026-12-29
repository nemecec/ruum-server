# The Postgres createInvitation does not look at the removals (card SMALL-49, backlog T-594). Rule: an
# invitation that an admin sends after a removal is always a new one, also when the time of the
# removal is ahead of the clock. Needs DATABASE_URL.
DESCRIPTION="a new invitation can have a time before a stored removal (Postgres)"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/\(select max\(greatest\(p\.updated_at, p\.invitations_until\)\)/(select max(p.updated_at) filter (where false)/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_a_removal_covers_an_invitation_dated_later_and_allows_a_new_one -- --exact"
PLACEHOLDER=0
