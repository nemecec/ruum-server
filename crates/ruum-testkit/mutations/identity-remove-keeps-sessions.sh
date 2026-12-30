# A removed identity leaves the sessions that began with it (card A-34).
# Security rule: a removal ends the other sessions of the removed identity (design 4.2.1).
DESCRIPTION="memory remove_identity ends no other session"
FILE="crates/ruum-core/src/identity/memory.rs"
PERL='s/r\.identity_id\.is_none_or\(\|i\| i == identity_id\)/false/'
TESTS="-p ruum-core --lib identity::tests::memory_impl::a_removal_ends_the_sessions_of_the_identity -- --exact"
PLACEHOLDER=0
