# The sweep does not look at the starts before a release (card PROVSAFE).
DESCRIPTION="the instance of a lost start before a release runs on"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/let mut stopped = self\.inner\.stop_stray_release_starts\(\)\.await;/let mut stopped = 0;/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::trash::the_sweep_ends_what_a_lost_start_before_a_release_left::in_memory -- --exact"
PLACEHOLDER=0
