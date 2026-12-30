# `addGrant` reads the grantee's membership without `for share` (backlog S-53): a grant that
# races `removeMember` can survive the removal. Needs DATABASE_URL.
DESCRIPTION="the Postgres addGrant reads membership without a share lock"
FILE="crates/ruum-core/src/sharing/postgres.rs"
PERL='s/Some\(lock_member_role\(&mut tx, ctx\.tenant, \*id\)\.await\?\)/Some(member_role(\&mut tx, ctx.tenant, *id).await?)/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_node_grant_racing_remove_member_leaves_nothing -- --exact"
PLACEHOLDER=0
