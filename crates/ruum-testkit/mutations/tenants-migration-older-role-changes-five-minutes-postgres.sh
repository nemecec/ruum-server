# The second migration of the role changes gives them five minutes and not a day (card SMALL-50,
# T-619). Rule: an invitation whose audit entry is less than a day later than the change to a lower
# role of an older server never raises the role. Needs DATABASE_URL.
DESCRIPTION="the migration gives the role changes of older servers five minutes"
FILE="migrations/0101_role_lowered_audit_times.sql"
PERL='s/interval .1 day./interval \x275 minutes\x27/g'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_the_migration_gives_older_role_changes_a_day -- --exact"
PLACEHOLDER=0
