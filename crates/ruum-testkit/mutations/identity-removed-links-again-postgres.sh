# The same in Postgres (card A-34). Needs DATABASE_URL.
DESCRIPTION="Postgres upsert_from_login ignores removed_identities"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/\(held && !removed\)\.then_some\(u\)/{ let _ = removed; held }.then_some(u)/'
TESTS="-p ruum-core --lib identity::tests::postgres_impl::a_removed_identity_does_not_come_back_by_itself -- --exact"
PLACEHOLDER=0
