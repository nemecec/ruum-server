# `addGrant` to an address does not take the limit lock (card PEOPLE; Kimi PEOPLE-1). Security
# rule: a grant that was on the way while the person was removed must not let them in again.
# Needs DATABASE_URL.
DESCRIPTION="a Postgres grant to an address misses a removal"
FILE="crates/ruum-core/src/sharing/postgres.rs"
PERL='s/if matches!\(grantee, Grantee::Email \{ \.\. \}\) \{/if false {/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_nothing_made_during_a_removal_survives_it -- --exact"
PLACEHOLDER=0
