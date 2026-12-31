# The in-memory node store copies large folders without a limit.
# Rule: a large copy takes a turn (nodes/large.rs).
DESCRIPTION="The in-memory store takes no turn for a large copy"
FILE="crates/ruum-core/src/nodes/memory.rs"
PERL='s/let _large = self\.large\.take_in\(ctx, held, sources\.len\(\)\)\?;//'
TESTS="-p ruum-core --lib nodes::conformance::memory_stores_conform"
PLACEHOLDER=0
