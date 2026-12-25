# The in-memory updateMember keeps open higher-role invitations to the member's verified address
# when the member's role or content role is lowered (card INV-ROLE).
DESCRIPTION="the in-memory updateMember keeps higher-role invitations to the member's address"
FILE="crates/ruum-core/src/tenants/memory.rs"
PERL='s/revoke_invitations\(&mut st, ctx\.tenant, above\)/{ let _ = above; 0 }/'
TESTS="-p ruum-core --lib tenants::tests::memory_impl::a_role_change_downwards_ends_higher_invitations_and_refuses_older_ones -- --exact"
PLACEHOLDER=0
