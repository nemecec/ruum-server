# The Postgres role_lowered_at ignores open invitations dated ahead of the database clock
# (card INV-ROLE). Needs DATABASE_URL.
DESCRIPTION="role_lowered_at ignores an open invitation dated later (Postgres)"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/\(select max\(i\.created_at\) from invitations i where/(select max(i.created_at) filter (where false) from invitations i where/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_a_role_lowering_covers_an_invitation_dated_later -- --exact"
PLACEHOLDER=0
