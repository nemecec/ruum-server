# `addAppRoleGrant` reads the grantee's membership without `for share` (backlog S-53): a role
# grant that races `removeMember` can survive the removal. Needs DATABASE_URL.
DESCRIPTION="the Postgres addAppRoleGrant reads membership without a share lock"
FILE="crates/ruum-core/src/apps/roles/postgres.rs"
PERL='s/select role from memberships where tenant_id = \$1 and user_id = \$2 for share/select role from memberships where tenant_id = \$1 and user_id = \$2/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_app_role_grant_racing_remove_member_leaves_nothing -- --exact"
PLACEHOLDER=0
