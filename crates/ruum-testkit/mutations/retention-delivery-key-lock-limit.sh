# Card ERASE-1 (review). Design 12.7: a migration that waits for a long delivery does not hold up
# the running release without a limit. Needs DATABASE_URL.
DESCRIPTION="the migration waits for a delivery without a limit"
FILE="migrations/0082_provider_deliveries_without_journal_fk.sql"
PERL='s/^set local lock_timeout = .5s.;$//m'
TESTS="-p ruum-core --lib retention::tests::the_migration_gives_up_behind_a_long_delivery -- --exact"
PLACEHOLDER=0
