# The Postgres `updateGrant` does not look again whether the caller is in the tenant (card PEOPLE).
# Security rule: a person whose removal came first raises no right. Needs DATABASE_URL.
DESCRIPTION="a removed caller still raises a grant in Postgres"
FILE="crates/ruum-core/src/sharing/postgres.rs"
PERL='s/(changes no right \(card PEOPLE\)\.\s+)caller_role\(&mut tx, ctx\)\.await\?;/$1/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_a_removed_person_gives_themselves_nothing -- --exact"
PLACEHOLDER=0
