# An email app role grant on a trashed app node binds at sign-in (backlog S-44, TREE1-RC-3).
# Security rule: no relationship comes to an app node in the trash while a purge may be deleting
# its tuples. Needs DATABASE_URL.
DESCRIPTION="an email app role grant on a trashed app binds"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/where tenant_id = \$1 and trashed_at is null and id in/where tenant_id = \$1 and id in/; s/where g\.tenant_id = \$1 and n\.trashed_at is null/where g.tenant_id = \$1/; s/where r\.tenant_id = \$1 and n\.trashed_at is null/where r.tenant_id = \$1/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_email_app_role_grant_binds_at_sign_in_and_respects_policy -- --exact"
PLACEHOLDER=0
