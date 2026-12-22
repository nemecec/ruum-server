# The reserves of the egress counters come on top of the ceiling (card I-8; independent Kimi
# review, I8-03).
DESCRIPTION="the egress counters grow with the number of spaces"
FILE="crates/ruum-egress/src/usage.rs"
PERL='s/map\.len\(\) >= self\.room\.all\s*\|\| //'
TESTS="-p ruum-egress --lib usage::tests::the_ceiling_holds_for_any_number_of_tenants -- --exact"
PLACEHOLDER=0
