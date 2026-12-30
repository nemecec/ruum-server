# The cross-replica database sweep resets its cursor instead of advancing past a full batch
# (card LR-4, critic finding 12).
# Invariant: 100 slots whose stop always fails must not block the 101st slot.
DESCRIPTION="Sandbox DB sweep fails to advance its cursor past 100 failing stops"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/if batch\.len\(\) >= DB_SWEEP_BATCH as usize \{/if false && batch.len() >= DB_SWEEP_BATCH as usize {/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::failing_stops_do_not_block_the_next_retired_slot_in_memory -- --exact"
PLACEHOLDER=0
