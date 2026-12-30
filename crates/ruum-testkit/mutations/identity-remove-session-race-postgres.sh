# A removal does not wait for a sign-in that is writing its session (card A-34).
# Security rule: no session of a removed identity outlives the removal. Needs DATABASE_URL.
DESCRIPTION="Postgres remove_identity drops 'for update' on the identity"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/select 1 from identities where id = \$1 for update/select 1 from identities where id = \$1/'
TESTS="-p ruum-core --lib identity::tests::postgres_a_removal_finds_the_session_of_a_sign_in_that_runs -- --exact"
PLACEHOLDER=0
