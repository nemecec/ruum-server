# The Postgres identity store links a new identity without checking `holds_address!`.
# Security rule: a sign-in with a new identity links to an existing account only while that
# account holds the address now (`holds_address!` in crates/ruum-core/src/identity/mod.rs).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres upsert_from_login drops 'and {HOLDS_ADDRESS_U}' when linking a new identity"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/and u\.deleted_at is null and \{HOLDS_ADDRESS_U\}\)/and u.deleted_at is null)/'
TESTS="-p ruum-core --lib identity::tests::postgres_impl::a_new_identity_links_only_while_the_account_holds_the_address"
PLACEHOLDER=0
