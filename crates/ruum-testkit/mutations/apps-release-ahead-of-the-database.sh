# A server whose clock runs ahead gives a release a time in the future (card SMALL-48).
DESCRIPTION="the time of a release does not look at the clock of the database"
FILE="crates/ruum-core/src/apps/store/postgres.rs"
PERL='s/least\(\$1::timestamptz, clock_timestamp\(\)\)/greatest(\$1::timestamptz, clock_timestamp())/'
TESTS="-p ruum-core --lib apps::store::conformance::tests::a_release_is_never_ahead_of_the_database -- --exact"
PLACEHOLDER=0
