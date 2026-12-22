# A late report of an earlier hour adds nothing (card I-8; Kimi review 2 of I-8, finding 2): its
# requests stay in the later hour, or month.
DESCRIPTION="a late report leaves its requests in the wrong hour"
FILE="crates/ruum-core/src/usage/requests.rs"
PERL='s/change\.retain\(\|_, n\| \*n != 0\);/change.retain(|_, n| *n > 0);/'
TESTS="-p ruum-core --lib usage::store_tests::in_postgres::counts_requests_once -- --exact"
PLACEHOLDER=0
