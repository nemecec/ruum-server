# Two replicas change the suspension of an app without the lock of its space (card I-8; Kimi
# review of I-8, finding 4). Rule: an app suspended by a cap always has its stored suspension.
DESCRIPTION="the lock of a space's suspensions locks nothing"
FILE="crates/ruum-core/src/usage/postgres.rs"
PERL='s/select pg_advisory_xact_lock\(\$1, hashtext\(\$2\)\)/select \$1::int, hashtext(\$2)/'
TESTS="-p ruum-core --lib usage::store_tests::in_postgres::suspensions_and_locks -- --exact"
PLACEHOLDER=0
