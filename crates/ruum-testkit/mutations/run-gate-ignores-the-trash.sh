# The one rule does not look at the trash (card TRASHSTOP).
DESCRIPTION="an app in the trash may run"
FILE="crates/ruum-core/src/apps/run_gate.rs"
PERL='s/if standing\.trashed \{/if false \&\& standing.trashed {/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::trash::the_trash_stops_the_live_instance_and_the_previews::in_memory -- --exact"
PLACEHOLDER=0
