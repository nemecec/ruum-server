# `addAppRoleGrant` to an address does not take the limit lock (card PEOPLE; Kimi PEOPLE-1).
# Security rule as in sharing-email-grant-without-limit-lock-postgres. Needs DATABASE_URL.
DESCRIPTION="a Postgres app role grant to an address misses a removal"
FILE="crates/ruum-core/src/apps/roles/postgres.rs"
PERL='s/if matches!\(grant\.grantee, Grantee::Email \{ \.\. \}\) \{/if false {/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_nothing_made_during_a_removal_survives_it -- --exact"
PLACEHOLDER=0
