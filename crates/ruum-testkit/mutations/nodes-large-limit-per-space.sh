# One space runs any number of large moves, restores and copies.
# Rule: large moves, restores and copies have a limit per space (nodes/large.rs).
DESCRIPTION="LargeTurns::take does not count the operations of the space"
FILE="crates/ruum-core/src/nodes/large.rs"
PERL='s/\*n >= LARGE_PER_SPACE/*n >= usize::MAX/'
TESTS="-p ruum-core --lib nodes::large::tests"
PLACEHOLDER=0
