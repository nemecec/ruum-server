# The migration gives the role changes of the previous release no time (card INV-ROLE). Rule: an
# invitation of before a change to a lower role never raises the role, also after the upgrade. Needs
# DATABASE_URL.
DESCRIPTION="the migration leaves the role changes of the previous release without a time"
FILE="migrations/0081_role_lowered_times.sql"
PERL='s/greatest\(m\.role_lowered_at, l\.at\)/m.role_lowered_at/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_the_migration_covers_role_changes_of_the_previous_release -- --exact"
PLACEHOLDER=0
