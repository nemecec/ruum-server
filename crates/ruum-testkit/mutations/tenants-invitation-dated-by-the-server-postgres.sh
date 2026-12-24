# The Postgres createInvitation does not date the invitation by the clock that dates a removal (card
# PEOPLE). Security rule: an invitation of before a removal, made by a server with a clock ahead,
# never lets the person in again. Needs DATABASE_URL.
DESCRIPTION="an invitation has another clock than a removal"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/select clock_timestamp\(\) as at/select now() as at/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_the_database_dates_an_invitation -- --exact"
PLACEHOLDER=0
