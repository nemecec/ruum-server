# The Postgres updateMember keeps open higher-role invitations to the member's verified address
# when the member's role or content role is lowered (card INV-ROLE). Needs DATABASE_URL.
DESCRIPTION="the Postgres updateMember keeps higher-role invitations to the member's address"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/revoke_invitations_to_above\(&mut tx, ctx\.tenant, &email, new\)\.await\?/0/'
TESTS="-p ruum-core --lib tenants::tests::postgres_impl::a_role_change_downwards_ends_higher_invitations_and_refuses_older_ones -- --exact"
PLACEHOLDER=0
