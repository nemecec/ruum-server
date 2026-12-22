# A run that ends exactly on the hour puts a second into the next hour, or month (card I-8; Kimi
# reviews 2 and 3 of I-8).
DESCRIPTION="a run that ends on the hour counts in the next one"
FILE="crates/ruum-core/src/usage/runtime.rs"
PERL='s/let mut here = \(end - hour\)\.whole_seconds\(\);/let mut here = (end - hour).whole_seconds().max(1);/'
TESTS="-p ruum-core --lib usage::runtime::tests::a_run_is_split_over_its_hours -- --exact"
PLACEHOLDER=0
