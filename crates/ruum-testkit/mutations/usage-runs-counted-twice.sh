# Every record of a run adds its whole time (card I-8; Kimi review 2 of I-8, finding 3).
DESCRIPTION="each record of a run counts all its seconds"
FILE="crates/ruum-core/src/usage/postgres.rs"
PERL='s/r\.count_after\(counted\.unwrap_or\(0\), &mut added\);/{ let _ = counted; r.count_after(0, \&mut added); }/'
TESTS="-p ruum-core --lib usage::store_tests::in_postgres::counts_runs_once -- --exact"
PLACEHOLDER=0
