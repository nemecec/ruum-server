# Removing a sign-in identity skips checking that at least one other identity remains
# (card A-34).
# Security rule: an account must always keep at least one way to sign in, including under
# concurrent removal requests (design 4.2.1).
DESCRIPTION="remove identity allows deleting the last identity"
FILE="crates/ruum-core/src/identity/memory.rs"
PERL='s/if before\.len\(\) <= 1 \{/if false {/'
TESTS="-p ruum-core --lib identity::tests::memory_impl::remove_identity_requires_another_remaining_including_concurrent_requests -- --exact"
PLACEHOLDER=0
