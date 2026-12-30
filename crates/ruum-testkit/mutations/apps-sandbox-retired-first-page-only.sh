# The sweep always reads the first page of the retired slots (card LR-4).
DESCRIPTION="slots whose stop fails hide every later one"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/\.filter\(\|_\| page\.len\(\) >= RETIRED_PAGE as usize\)/.filter(|_| false)/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::failing_stops_do_not_hide_the_next_retired_slot::in_memory -- --exact"
PLACEHOLDER=0
