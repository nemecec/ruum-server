# The Postgres createInvitation counts the end of an invitation from its own date (card INV-ROLE).
# Rule: an invitation ends the usual days from now, also when a stored role change moves its date
# ahead of the clock. Needs DATABASE_URL.
DESCRIPTION="an invitation ends later when its date is ahead of the clock (Postgres)"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/n\.at \+ make_interval\(days => \$9\)/c.at + make_interval(days => \$9)/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_a_role_lowering_covers_an_invitation_dated_later -- --exact"
PLACEHOLDER=0
