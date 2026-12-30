# The sandbox sweep treats a store read error as not-serving instead of failing safe (card LR-4).
# Invariant: a store error stops nothing.
DESCRIPTION="Sandbox sweep stops instances when the store read fails"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s|// A store error decides nothing: the next sweep tries again\.\n(\s+)_ => true,|// A store error decides nothing: the next sweep tries again.\n$1_ => false,|'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_store_error_stops_nothing_in_memory -- --exact"
PLACEHOLDER=0
