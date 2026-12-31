# A person makes reveal requests without a limit (card PROVSAFE).
DESCRIPTION="a reporter gets any number of requests"
FILE="crates/ruum-core/src/issues/postgres.rs"
PERL='s/> mailing::REVEAL_REQUEST_PER_USER/> i64::MAX/'
TESTS="-p ruum-core --lib issues::postgres::tests::a_field_is_asked_once_until_the_answer -- --exact"
PLACEHOLDER=0
