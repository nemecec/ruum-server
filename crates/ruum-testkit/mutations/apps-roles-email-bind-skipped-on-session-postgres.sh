# The Postgres web-session bind check ignores `app_role_grants` when no node email grant exists
# (backlog S-44). Needs DATABASE_URL.
DESCRIPTION="the Postgres bind check skips app_role_grants without a node grant"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/or exists \(select 1 from app_role_grants where grantee_kind = '\''email'\''/or false and exists (select 1 from app_role_grants where grantee_kind = '\''email'\''/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_email_app_role_grant_binds_at_sign_in_and_respects_policy -- --exact"
PLACEHOLDER=0
