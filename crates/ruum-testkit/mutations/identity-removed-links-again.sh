# A removed identity comes back by its verified address (card A-34).
# Security rule: only an explicit link adds a removed identity again (design 4.2.1).
DESCRIPTION="memory upsert_from_login ignores removed_identities"
FILE="crates/ruum-core/src/identity/memory.rs"
PERL='s/!st\.removed_identities\.contains\(&key\)/{ let _ = key; true }/'
TESTS="-p ruum-core --lib identity::tests::memory_impl::a_removed_identity_does_not_come_back_by_itself -- --exact"
PLACEHOLDER=0
