# As nodes-move-old-parent-postgres, for the memory store.
DESCRIPTION="the memory move does not compare the parent under the lock"
FILE="crates/ruum-core/src/nodes/memory.rs"
PERL='s/(tuples below depend on the old parent \(AUTHZ-2\)\.\s+if )row\.node\.parent_id != Some\(old_parent\)/${1}false/'
TESTS="-p ruum-core --lib nodes::conformance::races::memory_a_second_move_is_refused -- --exact"
PLACEHOLDER=0
