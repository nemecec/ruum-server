# A process that lost its claim overwrites the storage snapshot of the new holder (card I-8; Kimi
# review 2 of I-8, finding 4).
DESCRIPTION="a stale claim writes the storage snapshot"
FILE="crates/ruum-core/src/usage/postgres.rs"
PERL='s/and day = \$2 and claim = \$3 and measured_at is null/and day = \$2 and \$3::uuid is not null/'
TESTS="-p ruum-core --lib usage::store_tests::in_postgres::storage_days -- --exact"
PLACEHOLDER=0
