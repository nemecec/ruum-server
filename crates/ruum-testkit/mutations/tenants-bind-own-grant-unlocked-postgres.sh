# A bind at a sign-in locks the person's own grant on the node only after its first journal entry
# (card PEOPLE, the lock order of people and rights): a deadlock with updateGrant. Needs
# DATABASE_URL.
DESCRIPTION="a bind locks a row while it holds the journal counter"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/or \(grantee_kind = \x27user\x27 and grantee_user_id = \$4\)\) order by id for update/) order by id for update/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_a_bind_takes_the_journal_counter_last -- --exact"
PLACEHOLDER=0
