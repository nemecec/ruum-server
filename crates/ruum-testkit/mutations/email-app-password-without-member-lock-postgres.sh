# `createAppPassword` reads the membership without a lock (card PEOPLE; Kimi PEOPLE-4). Security
# rule: no password of before a removal works after a return. Needs DATABASE_URL.
DESCRIPTION="a Postgres app password misses the removal of its person"
FILE="crates/ruum-core/src/identity/postgres.rs"
PERL='s/(select 1 from memberships where tenant_id = \$1 and user_id = \$2) for share/$1/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_nothing_made_during_a_removal_survives_it -- --exact"
PLACEHOLDER=0
