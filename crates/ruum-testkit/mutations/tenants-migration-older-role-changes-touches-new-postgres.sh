# The second migration of the role changes takes also those of this release (card SMALL-50, T-619).
# Rule: a change that recorded its own time keeps it, so an invitation of after it works. Needs
# DATABASE_URL.
DESCRIPTION="the migration moves the time of role changes that have an exact one"
FILE="migrations/0099_role_lowered_audit_times.sql"
PERL='s/^\s+and not a\.data \? .waiting_invitations_ended.\n//m'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_the_migration_gives_older_role_changes_a_day -- --exact"
PLACEHOLDER=0
