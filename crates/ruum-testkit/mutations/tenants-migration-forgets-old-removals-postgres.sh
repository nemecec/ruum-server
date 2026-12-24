# The migration leaves the removals of the previous release as they are (card PEOPLE; Kimi
# PEOPLE-R6-2). Security rule: what waited before a removal never binds to the removed person, also
# when the clocks of two servers differ. Needs DATABASE_URL.
DESCRIPTION="a grant of before an old removal, dated later, binds after the upgrade"
FILE="migrations/0079_removal_times.sql"
PERL='s/set updated_at = w\.newest/set updated_at = p.updated_at/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_the_migration_covers_removals_of_the_previous_release -- --exact"
PLACEHOLDER=0
