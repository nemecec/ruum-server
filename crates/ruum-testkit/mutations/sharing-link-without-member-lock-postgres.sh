# `createShareLink` does not lock the membership of the person (card PEOPLE; Kimi PEOPLE-4).
# Security rule: no share link of a removed person opens anything. Needs DATABASE_URL.
DESCRIPTION="a Postgres share link misses the removal of its maker"
FILE="crates/ruum-core/src/sharing/postgres.rs"
PERL='s/&& lock_member_role\(&mut tx, ctx\.tenant, u\)/&& member_role(&mut tx, ctx.tenant, u)/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_nothing_made_during_a_removal_survives_it -- --exact"
PLACEHOLDER=0
