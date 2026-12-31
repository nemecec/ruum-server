# Postgres takes a second open request for a field (card PROVSAFE).
DESCRIPTION="a reporter is asked twice for one field"
FILE="crates/ruum-core/src/issues/postgres.rs"
PERL='s/check_not_asked\(&open, &req\.fields\)\?;/let _ = \&open;/'
TESTS="-p ruum-core --lib issues::postgres::tests::a_field_is_asked_once_until_the_answer -- --exact"
PLACEHOLDER=0
