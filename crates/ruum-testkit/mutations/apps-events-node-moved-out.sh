# The event says where a file went (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the event says where a file went"
FILE="crates/ruum-core/src/apps/events/delivery/nodes.rs"
PERL='s/above\.filter\(\|a\| id == target \|\| a\.contains\(&target\)\)/above/'
TESTS="-p ruum-core --lib apps::bindings::tests::nodes::a_file_that_left_is_gone_also_when_the_app_sees_its_new_place -- --exact"
PLACEHOLDER=0
