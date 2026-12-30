# The old instance waits for a new one that waits for its room (card LR-4).
DESCRIPTION="an app on a full node is down until the drain ends"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/InstanceState::Starting => age < start_wait,/InstanceState::Starting => true,/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::an_old_instance_makes_room_for_the_new_one::in_memory -- --exact"
PLACEHOLDER=0
