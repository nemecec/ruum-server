# A start whose lease lives counts as abandoned (card LR-4).
DESCRIPTION="the sweep stops the start of another process while it runs"
FILE="crates/ruum-core/src/apps/store/memory.rs"
PERL='s/slot\.pending\.filter\(\|_\| !lease_live\)/slot.pending.filter(|_| !lease_live || true)/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_crashed_start_of_a_retired_version_ends::in_memory -- --exact"
PLACEHOLDER=0
