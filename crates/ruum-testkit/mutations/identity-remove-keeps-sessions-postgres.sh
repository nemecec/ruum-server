# The same in Postgres (card A-34). Needs DATABASE_URL.
DESCRIPTION="Postgres remove_identity ends no other session"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/and ended_at is null and \(identity_id = \$3 or identity_id is null\) returning id/and ended_at is null and identity_id = \$3 and false returning id/'
TESTS="-p ruum-core --lib identity::tests::postgres_impl::a_removal_ends_the_sessions_of_the_identity -- --exact"
PLACEHOLDER=0
