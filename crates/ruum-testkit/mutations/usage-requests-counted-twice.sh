# The cumulative count of a gateway slot is added whole each time it is reported (card I-8; Kimi
# review of I-8, finding 1). Rule: a report that comes again counts only what is new.
DESCRIPTION="every report of a gateway slot adds its whole count"
FILE="crates/ruum-core/src/usage/postgres.rs"
PERL='s/let new = requests\.saturating_sub\(seen\);/let _ = seen;\n            let new = *requests;/'
TESTS="-p ruum-core --lib usage::store_tests::in_postgres::counts_requests_once -- --exact"
PLACEHOLDER=0
