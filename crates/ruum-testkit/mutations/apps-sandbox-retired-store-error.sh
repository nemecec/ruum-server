# The sweep takes a store that fails for a deployment that no longer serves (card LR-4).
DESCRIPTION="a store error stops the instances that the process holds"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/(the next sweep tries again\.\s+_ => )true,/${1}false,/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::a_store_error_stops_nothing_in_memory -- --exact"
PLACEHOLDER=0
