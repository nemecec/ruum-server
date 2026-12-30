# The sweep reads no retired slots from the store (card LR-4, backlog I613-12).
DESCRIPTION="the instance of a process that is gone runs on after its deployment is replaced"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/self\.inner\.adopt_retired\(\)\.await;//'
TESTS="-p ruum-core --lib apps::sandboxes::tests::another_replica_stops_the_instance_of_a_process_that_is_gone::in_memory -- --exact"
PLACEHOLDER=0
