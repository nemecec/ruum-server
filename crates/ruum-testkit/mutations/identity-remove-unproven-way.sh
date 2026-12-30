# An identity that nobody signed in with lately counts as the way that remains (card A-34).
# Security rule: a removal needs another identity that a recent sign-in showed to work.
DESCRIPTION="works_now accepts every other identity"
FILE="crates/ruum-core/src/identity/mod.rs"
PERL='s/session_identity == Some\(identity\.id\) \|\| is_fresh_sign_in\(identity\.linked_at, now\)/session_identity == Some(identity.id) || identity.linked_at <= now/'
TESTS="-p ruum-core --lib identity::tests::memory_a_removal_needs_another_way_that_works -- --exact"
PLACEHOLDER=0
