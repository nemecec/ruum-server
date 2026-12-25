# The migration of the role changes orders invitations by their own date and not by the audit (card
# INV-ROLE). Rule: an invitation of before a change to a lower role never raises the role, whatever
# clock dated it. Needs DATABASE_URL.
DESCRIPTION="the migration trusts the date that a server gave an invitation"
FILE="migrations/0081_role_lowered_times.sql"
PERL='s/made - interval .5 minutes. as at/created_at - interval \x275 minutes\x27 as at/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_the_migration_covers_role_changes_of_the_previous_release -- --exact"
PLACEHOLDER=0
