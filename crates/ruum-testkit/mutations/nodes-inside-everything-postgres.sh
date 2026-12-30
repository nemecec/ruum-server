# Every node counts as inside the folder of the scope.
# Security rule: the scope of an agent holds only the folder and what is below it (nodes/postgres.rs,
# `inside`).
DESCRIPTION="inside() says yes at the end of the tree"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/let Some\(node\) = at else \{\s*break false;?\s*\}/let Some(node) = at else { break true }/'
TESTS="-p ruum-core --lib nodes::conformance::postgres_stores_conform"
PLACEHOLDER=0
