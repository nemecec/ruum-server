# The in-memory removeMember leaves the open invitations to the person's address (card PEOPLE).
DESCRIPTION="the in-memory removeMember keeps the invitations to the address"
FILE="crates/ruum-core/src/tenants/memory.rs"
PERL='s/let waiting_invitations = revoke_invitations\(&mut st, ctx\.tenant, to_them\);/let _ = to_them; let waiting_invitations = 0;/'
TESTS="-p ruum-core --lib tenants::tests::memory_impl::an_open_invitation_does_not_bring_a_removed_person_back -- --exact"
PLACEHOLDER=0
