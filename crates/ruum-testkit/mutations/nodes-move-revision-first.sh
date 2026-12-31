# The in-memory node store compares the revision of a move only under the lock.
# Rule: a move with an old revision is refused before the check of the targets.
DESCRIPTION="The in-memory store does not compare if_revision before the targets"
FILE="crates/ruum-core/src/nodes/memory.rs"
PERL='s/(again under the lock\.\n)\s*rules::check_revision\(&row\.node, req\.if_revision\)\?;/$1/'
TESTS="-p ruum-core --lib nodes::conformance::memory_stores_conform"
PLACEHOLDER=0
