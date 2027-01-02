# The event has the ID of a person on the platform (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the event has the ID of a person on the platform"
FILE="crates/ruum-core/src/apps/events/delivery/nodes.rs"
PERL='s/let known = \|id: Uuid\| pairwise\(key\.as_bytes\(\), h\.app, id\)/let known = |id: Uuid| (pairwise(key.as_bytes(), h.app, id), id.to_string()).1/'
TESTS="-p ruum-core --lib apps::bindings::tests::nodes::each_change_of_a_bound_folder_comes_with_the_state_of_the_file -- --exact"
PLACEHOLDER=0
