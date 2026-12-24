# An email app role grant on a trashed app node binds at sign-in (backlog S-44, TREE1-RC-3).
# Security rule: no relationship comes to an app node in the trash while a purge may be deleting
# its tuples. Needs DATABASE_URL.
DESCRIPTION="an email app role grant on a trashed app binds"
FILE="crates/ruum-core/src/apps/roles/postgres.rs"
PERL='s/select id from nodes where tenant_id = \$1 and trashed_at is null and id in/select id from nodes where tenant_id = \$1 and id in/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_email_app_role_grant_binds_at_sign_in_and_respects_policy -- --exact"
PLACEHOLDER=0
