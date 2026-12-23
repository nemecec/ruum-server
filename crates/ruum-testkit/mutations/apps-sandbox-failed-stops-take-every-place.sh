# The sweep tries the same instances first each time (card DB-RENEW, Kimi's independent review,
# finding 4).
DESCRIPTION="instances that cannot be stopped keep every other one from its replacement"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/slot\.renew_tried = Some\(\(id, tokio::time::Instant::now\(\)\)\);/slot.renew_tried = None;/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::instances_that_cannot_be_stopped_leave_room_in_the_next_sweep -- --exact"
PLACEHOLDER=0
