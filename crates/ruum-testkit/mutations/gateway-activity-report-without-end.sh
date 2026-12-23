# The core works on a report for longer than the gateway waits (card LR-2, Kimi review, finding 2).
DESCRIPTION="a report of open connections has no time limit"
FILE="crates/ruum-api/src/internal.rs"
PERL='s/tokio::time::timeout\(all, every\)/tokio::time::timeout(all * 1000, every)/'
TESTS="-p ruum-api --lib internal::tests::upstream_route::an_activity_report_ends_in_its_time -- --exact"
PLACEHOLDER=0
