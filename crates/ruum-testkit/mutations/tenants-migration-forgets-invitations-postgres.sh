# The migration does not move an old removal past the open invitations of just after it (card
# PEOPLE). Security rule: an invitation of before a removal never lets the person in again, also
# when the clocks of two servers differ. Needs DATABASE_URL.
DESCRIPTION="an invitation of before an old removal, dated later, works after the upgrade"
FILE="migrations/0090_removal_times.sql"
PERL='s/where accepted_at is null and revoked_at is null/where false/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_the_migration_covers_removals_of_the_previous_release -- --exact"
PLACEHOLDER=0
