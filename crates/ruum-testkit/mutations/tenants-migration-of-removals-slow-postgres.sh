# The migration of the removals looks through all open invitations of a tenant for each removal (card
# SMALL-49, backlog T-592). Rule: its work grows with the rows and not with their product, so one
# tenant with a long audit log does not hold up a release. Needs DATABASE_URL.
DESCRIPTION="the migration of the removals is slow with many invitations and removals"
FILE="migrations/0100_removal_audit_times.sql"
PERL='s/max\(o\.created_at\) over \(partition by o\.tenant_id order by o\.at\)/(select max(x.created_at) from open x where x.tenant_id = o.tenant_id and x.made <= o.at + interval \x275 minutes\x27)/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_the_migration_of_the_removals_is_quick -- --exact"
PLACEHOLDER=0
