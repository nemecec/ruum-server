# A move works with the parent that it read before the lock (card TREE-1, AUTHZ-2 and FILES-3).
# Security rule: a node has the one parent of its row in the graph; a second one keeps access for
# people who lost it, and no list shows it.
DESCRIPTION="the Postgres move does not compare the parent under the lock"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/(but the name changes \(AUTHZ-2, FILES-3\)\.\s+if )row\.node\.parent_id != Some\(old_parent\)/${1}false/'
TESTS="-p ruum-core --lib nodes::conformance::races::postgres_a_second_move_is_refused -- --exact"
PLACEHOLDER=0
