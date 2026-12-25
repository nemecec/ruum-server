# The Postgres createInvitation does not take the limit lock (card INV-ROLE). Rule: an invitation is
# stored before a role change, which then covers it, or it is dated after it. Needs DATABASE_URL.
DESCRIPTION="the Postgres createInvitation takes no lock"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/        hold::lock_for_count\(&mut tx, ctx\.tenant\)\.await\?;\n        require_role\(/        require_role(/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_an_invitation_waits_for_a_role_change -- --exact"
PLACEHOLDER=0
