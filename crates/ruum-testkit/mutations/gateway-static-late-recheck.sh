DESCRIPTION="a static file that begins late goes out before the recheck"
FILE="crates/ruum-gateway/src/lib.rs"
PERL='s/let late = first <= tokio::time::Instant::now\(\);/let late = false;/'
TESTS="-p ruum-gateway --lib static_recheck_tests::a_file_that_begins_late_waits_for_one_recheck"
