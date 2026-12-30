# The Postgres node store returns no member-link targets when moving or restoring a subtree.
# Security rule: moving or restoring a member link or a folder containing member links into
# another folder checks `Permission::Share` on every existing target within the subtree bound
# (nodes/postgres.rs).
DESCRIPTION="Postgres subtree_member_targets returns an empty target set"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/if rows\.len\(\) > max \{\s*return Err\(rules::too_many_member_links\(max\)\);\s*\}\s*Ok\(rows\.into_iter\(\)\.map\(NodeId\)\.collect\(\)\)/let _ = (rows, max); Ok(HashSet::new())/'
TESTS="-p ruum-core --lib nodes::conformance::postgres_stores_conform"
PLACEHOLDER=0
