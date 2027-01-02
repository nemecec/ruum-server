# Another change at the same place has the same ID (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="another change at the same place has the same ID"
FILE="crates/ruum-core/src/apps/events/delivery/nodes.rs"
PERL='s/let parts: \[&\[u8\]; 3\] = \[([^\]]+), &at\]/let _ = at;\n    let parts: [&[u8]; 2] = [$1]/'
TESTS="-p ruum-core --lib apps::bindings::tests::nodes::postgres_the_same_place_after_a_restore_is_another_event -- --exact"
PLACEHOLDER=0
