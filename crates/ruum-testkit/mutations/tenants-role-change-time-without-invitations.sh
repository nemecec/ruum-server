# The in-memory role_lowered_at ignores open invitations with a later date (card INV-ROLE). Rule: a
# change to a lower role covers every open invitation, as in Postgres.
DESCRIPTION="role_lowered_at ignores an open invitation dated later (memory)"
FILE="crates/ruum-core/src/tenants/memory.rs"
PERL='s/m\.role_lowered_at\.max\(newest_open\)/m.role_lowered_at.max(newest_open.filter(|_| false))/'
TESTS="-p ruum-core --lib tenants::tests::memory_a_role_lowering_covers_an_invitation_dated_later -- --exact"
PLACEHOLDER=0
