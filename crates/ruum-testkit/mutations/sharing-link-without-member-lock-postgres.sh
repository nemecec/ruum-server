# `createShareLink` does not lock the membership of the person (card PEOPLE; Kimi PEOPLE-4).
# Security rule: no share link of a removed person opens anything. Needs DATABASE_URL.
DESCRIPTION="a Postgres share link misses the removal of its maker"
FILE="crates/ruum-core/src/sharing/postgres.rs"
PERL='s/\n        caller_role\(&mut tx, ctx\)\.await\?;(\s+let policy)/$1/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_nothing_made_during_a_removal_survives_it -- --exact"
PLACEHOLDER=0
