# The migration of the removals orders invitations by their own date and not by the audit (card
# SMALL-49, backlog T-592). Security rule: an invitation of before a removal never lets the person in
# again, whatever clock dated it. Needs DATABASE_URL.
DESCRIPTION="the migration of the removals trusts the date that a server gave an invitation"
FILE="migrations/0100_removal_audit_times.sql"
PERL='s/made - interval .5 minutes. as at/created_at - interval \x275 minutes\x27 as at/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_the_migration_follows_the_audit_for_removals -- --exact"
PLACEHOLDER=0
