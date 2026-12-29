# The migration gives the removals of an older release no time for invitations (card SMALL-49, backlog
# T-592). Security rule: an invitation of before a removal never lets the person in again, also after
# the upgrade. Needs DATABASE_URL.
DESCRIPTION="the migration leaves the removals of an older release as they are"
FILE="migrations/0100_removal_audit_times.sql"
PERL='s/greatest\(p\.invitations_until, r\.at\)\nfrom/p.invitations_until\nfrom/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_the_migration_follows_the_audit_for_removals -- --exact"
PLACEHOLDER=0
