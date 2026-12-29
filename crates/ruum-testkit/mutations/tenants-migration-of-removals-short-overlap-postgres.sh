# The migration of the removals takes an invitation for a new one when its audit entry is five minutes
# later than the removal (card SMALL-49, backlog T-592; independent Kimi review, finding 1). Security
# rule: an entry has the time when its transaction began, so an invitation of before a slow removal
# can have a later one; it never lets the person in again. Needs DATABASE_URL.
DESCRIPTION="the migration of the removals trusts the audit order of a slow removal"
FILE="migrations/0100_removal_audit_times.sql"
PERL='s/interval \x271 day\x27/interval \x275 minutes\x27/g'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_the_migration_follows_the_audit_for_removals -- --exact"
PLACEHOLDER=0
