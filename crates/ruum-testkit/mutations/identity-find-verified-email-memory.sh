# The in-memory identity store resolves a verified email without checking `State::address_of`.
# Security rule: `IdentityStore::find_verified_email` returns a user only while that account
# holds the address now (`State::address_of`, matching `holds_address!` in Postgres).
DESCRIPTION="Memory find_verified_email checks users.email_verified instead of State::address_of"
FILE="crates/ruum-core/src/identity/memory.rs"
PERL='s/same_email\(&r\.user\.email, email\) && st\.address_of\(r\.user\.id\)\.is_some\(\)/r.user.email_verified && same_email(\&r.user.email, email)/'
TESTS="-p ruum-core --lib identity::tests::memory_impl::a_new_identity_links_only_while_the_account_holds_the_address"
PLACEHOLDER=0
