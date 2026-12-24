# A sweep that lost its lease goes on with its deletes (card IMAGE-LIFE, backlog T-303).
DESCRIPTION="a sweep without its lease is not told to stop"
FILE="crates/ruum-core/src/apps/sweep_lease.rs"
PERL='s/stop\.store\(true, Ordering::SeqCst\);/stop.store(false, Ordering::SeqCst);/'
TESTS="-p ruum-core --lib apps::lifecycle_tests::a_sweep_without_its_lease_deletes_nothing -- --exact"
PLACEHOLDER=0
