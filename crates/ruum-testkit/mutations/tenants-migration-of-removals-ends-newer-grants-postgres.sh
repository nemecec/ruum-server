# The binds of a sign-in use the time that only counts for invitations (card SMALL-49, backlog
# T-592). Rule: what an admin gave to an address after a removal still binds after the upgrade. Needs
# DATABASE_URL.
DESCRIPTION="the migration of the removals ends grants of after a removal"
FILE="crates/ruum-core/src/tenants/postgres.rs"
PERL='s/"select updated_at from principal_names where/"select greatest(updated_at, invitations_until) from principal_names where/'
TESTS="-p ruum-core --lib tenants::tests::email_grants::postgres_the_migration_of_removals_keeps_newer_rights -- --exact"
PLACEHOLDER=0
