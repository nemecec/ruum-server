# The memory driver reports no run that goes on (card I-8; Kimi review 2 of I-8, finding 3): an
# app that never scales to zero uses nothing, and no cap stops it.
DESCRIPTION="a run counts only when it ends"
FILE="crates/ruum-core/src/runtime/memory.rs"
PERL='s/if let \(InstanceState::Running, Some\(\(begun, run_started\)\)\)/if let (InstanceState::Stopped, Some((begun, run_started)))/'
TESTS="-p ruum-core --lib usage::service_tests::in_memory::a_run_counts_before_it_ends -- --exact"
PLACEHOLDER=0
