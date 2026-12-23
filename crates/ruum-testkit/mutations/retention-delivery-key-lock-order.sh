# Card ERASE-1 (review). Design 12.7: a migration does not break the writes of the running release.
# Needs DATABASE_URL.
DESCRIPTION="the migration locks the deliveries before the journal, against the order of the writers"
FILE="migrations/0075_provider_deliveries_without_journal_fk.sql"
PERL='s/^lock table journal, provider_deliveries in access exclusive mode;$//m'
TESTS="-p ruum-core --lib retention::tests::the_migration_waits_for_a_change_of_a_typed_node -- --exact"
PLACEHOLDER=0
