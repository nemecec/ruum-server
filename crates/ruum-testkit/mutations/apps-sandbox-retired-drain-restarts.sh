# Each release starts the drain of all old instances again (card LR-4).
DESCRIPTION="releases in a row keep an old instance running"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/since\.elapsed\(\) < self\.drain\.0 && //'
TESTS="-p ruum-core --lib apps::sandboxes::tests::another_replica_stops_the_instance_of_a_process_that_is_gone::in_memory -- --exact"
PLACEHOLDER=0
