# The migration of the role changes looks through all open invitations of a tenant for each change
# (card INV-ROLE). Rule: its work grows with the rows and not with their product, so one tenant with
# a long audit log does not hold up a release. Needs DATABASE_URL.
DESCRIPTION="the migration of the role changes is slow with many invitations and changes"
FILE="migrations/0096_role_lowered_times.sql"
PERL='s/max\(o\.created_at\) over \(partition by o\.tenant_id order by o\.at\)/(select max(x.created_at) from open x where x.tenant_id = o.tenant_id and x.made <= o.at + interval \x275 minutes\x27)/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_the_migration_of_the_role_changes_is_quick -- --exact"
PLACEHOLDER=0
