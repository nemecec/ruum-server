# Every round begins with the spaces that wait longest (card PROVSAFE).
DESCRIPTION="a space with few hooks waits for those with many"
FILE="crates/ruum-core/src/providers/deliveries.rs"
PERL='s/due\.sort_by_key\(\|t\| self\.last\.get\(t\)\.copied\(\)\.unwrap_or\(0\)\);//'
TESTS="-p ruum-core --lib providers::store::"
PLACEHOLDER=0
