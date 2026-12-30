# Linking an identity that already belongs to another account succeeds instead of failing with
# Conflict (card A-34).
# Security rule: an identity belonging to another account is never moved and never accepted by
# another user's link flow (design 4.2.1).
DESCRIPTION="link identity allows taking another account's identity"
FILE="crates/ruum-core/src/identity/memory.rs"
PERL='s/return Err\(identity_belongs_to_another_account\(\)\);/return Ok(LinkIdentityOutcome::AlreadyMine(existing.clone()));/'
TESTS="-p ruum-core --lib identity::tests::memory_impl::explicit_identity_link_never_moves_another_accounts_identity_and_keeps_unverified_email -- --exact"
PLACEHOLDER=0
