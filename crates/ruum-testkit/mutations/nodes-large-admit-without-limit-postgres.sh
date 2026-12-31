# Work of several steps gets no place of the limit.
# Rule: NodeStore::admit answers 429 when a large operation has no place (nodes/large.rs).
DESCRIPTION="The postgres store admits all work"
FILE="crates/ruum-core/src/nodes/postgres.rs"
PERL='s/self\.large\.admit\(ctx, items\)/self.large.admit(ctx, items.min(0))/'
TESTS="-p ruum-core --lib nodes::conformance::postgres_stores_conform"
PLACEHOLDER=0
