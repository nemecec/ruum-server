# The cross-replica database sweep of retired sandbox slots does nothing (card LR-4, I613-12).
# Invariant: when the process that started an instance is gone, another replica stops it from
# the shared sandbox_slots table.
DESCRIPTION="Sandbox sweep skips retired slots read from the database"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/for slot in batch \{/for slot in batch.into_iter().take(0) {/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::another_replica_stops_a_retired_instance_when_starter_is_gone_in_memory -- --exact"
PLACEHOLDER=0
