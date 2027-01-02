# The event says the parent of the bound folder (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the event says the parent of the bound folder"
FILE="crates/ruum-core/src/apps/events/delivery/nodes.rs"
PERL='s/\.filter\(\|_\| id != target\)//'
TESTS="-p ruum-core --lib apps::bindings::tests::nodes::each_change_of_a_bound_folder_comes_with_the_state_of_the_file -- --exact"
PLACEHOLDER=0
