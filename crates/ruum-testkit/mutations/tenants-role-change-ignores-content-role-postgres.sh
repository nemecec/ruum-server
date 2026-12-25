# The Postgres updateMember ignores content_role when ending open invitations to a member whose
# content role was lowered (card INV-ROLE). Needs DATABASE_URL.
DESCRIPTION="the Postgres updateMember ignores content_role when ending open invitations"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/and \(role > \$3 or \(role = \$3 and content_role > \$4\)\)/and (role > \$3 or (false and content_role > \$4))/'
TESTS="-p ruum-core --lib tenants::tests::postgres_impl::a_role_change_downwards_ends_higher_invitations_and_refuses_older_ones -- --exact"
PLACEHOLDER=0
