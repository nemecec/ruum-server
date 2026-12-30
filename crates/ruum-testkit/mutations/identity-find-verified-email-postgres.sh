# The Postgres identity store resolves a verified email without checking `holds_address!`.
# Security rule: `IdentityStore::find_verified_email` returns a user only while that account
# holds the address now (`holds_address!`).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="Postgres find_verified_email drops '{HOLDS_ADDRESS_U}'"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/and u\.deleted_at is null and \{HOLDS_ADDRESS_U\}"/and u.email_verified and u.deleted_at is null"/'
TESTS="-p ruum-core --lib identity::tests::postgres_impl::a_new_identity_links_only_while_the_account_holds_the_address"
PLACEHOLDER=0
