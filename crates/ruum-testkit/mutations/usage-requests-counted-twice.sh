# The cumulative count of a gateway slot is added whole each time it is reported (card I-8; Kimi
# review of I-8, finding 1). Rule: a report that comes again counts only what is new.
DESCRIPTION="every report of a gateway slot adds its whole count"
FILE="crates/ruum-core/src/usage/requests.rs"
PERL='s/\*n -= before\.get\(hour\)\.copied\(\)\.unwrap_or\(0\);/let _ = (\&before, hour, \&n);/'
TESTS="-p ruum-core --lib usage::store_tests::in_postgres::counts_requests_once -- --exact"
PLACEHOLDER=0
