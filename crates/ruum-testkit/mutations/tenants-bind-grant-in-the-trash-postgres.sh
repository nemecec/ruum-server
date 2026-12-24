# An email grant on a node in the trash binds at a sign-in (Kimi, TREE1-RC-3). Security rule: no
# relationship comes to a node while a purge deletes them.
DESCRIPTION="an email grant on a trashed node binds"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/where tenant_id = \$1 and trashed_at is null and id in/where tenant_id = \$1 and id in/; s/where g\.tenant_id = \$1 and n\.trashed_at is null/where g.tenant_id = \$1/; s/where r\.tenant_id = \$1 and n\.trashed_at is null/where r.tenant_id = \$1/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::an_email_grant_in_the_trash_does_not_bind -- --exact"
PLACEHOLDER=0
