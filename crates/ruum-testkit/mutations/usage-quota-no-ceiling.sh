# The reserves of the waiting usage come on top of the ceiling (card I-8; independent Kimi review,
# I8-03): with many spaces the memory of the process has no bound.
DESCRIPTION="the waiting usage grows with the number of spaces"
FILE="crates/ruum-core/src/usage/quota.rs"
PERL='s/all > self\.room\.all\s*\|\| //'
TESTS="-p ruum-core --lib usage::quota::tests::the_ceiling_holds_for_any_number_of_tenants -- --exact"
PLACEHOLDER=0
