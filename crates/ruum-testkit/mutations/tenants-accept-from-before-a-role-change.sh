# The in-memory acceptInvitation accepts an invitation made at or before the member's last
# downward role change even when it raises the role (card INV-ROLE).
DESCRIPTION="acceptInvitation accepts an invitation from before a downward role change (memory)"
FILE="crates/ruum-core/src/tenants/memory.rs"
PERL='s/&& inv\.created_at <= lowered/&& false \&\& inv.created_at <= lowered/'
TESTS="-p ruum-core --lib tenants::tests::memory_impl::a_role_change_downwards_ends_higher_invitations_and_refuses_older_ones -- --exact"
PLACEHOLDER=0
