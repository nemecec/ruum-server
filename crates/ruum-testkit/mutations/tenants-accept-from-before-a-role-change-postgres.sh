# The Postgres acceptInvitation accepts an invitation made at or before the member's last
# downward role change even when it raises the role (card INV-ROLE). Needs DATABASE_URL.
DESCRIPTION="acceptInvitation accepts an invitation from before a downward role change (Postgres)"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/&& inv\.created_at <= lowered/&& false \&\& inv.created_at <= lowered/'
TESTS="-p ruum-core --lib tenants::tests::postgres_impl::a_role_change_downwards_ends_higher_invitations_and_refuses_older_ones -- --exact"
PLACEHOLDER=0
