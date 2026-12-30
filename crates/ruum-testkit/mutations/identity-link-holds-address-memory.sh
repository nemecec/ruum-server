# The in-memory identity store links a new identity without checking `State::address_of`.
# Security rule: a sign-in with a new identity links to an existing account only while that
# account holds the address now (`State::address_of`, matching `holds_address!` in Postgres).
DESCRIPTION="Memory upsert_from_login checks users.email_verified instead of State::address_of"
FILE="crates/ruum-core/src/identity/memory.rs"
PERL='s/st\.address_of\(r\.user\.id\)\s*\.is_some_and\(\|e\| same_email\(&e, &email\)\)/r.user.email_verified && r.user.email.eq_ignore_ascii_case(&email)/'
TESTS="-p ruum-core --lib identity::tests::memory_impl::a_new_identity_links_only_while_the_account_holds_the_address"
PLACEHOLDER=0
