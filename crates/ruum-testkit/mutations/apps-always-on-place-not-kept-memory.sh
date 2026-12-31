# The place of an always-on app that is down stays its own (card LR-5b).
DESCRIPTION="a kept app takes no place in the memory store"
FILE="crates/ruum-core/src/apps/store/memory.rs"
PERL='s/\+ places;/+ places * 0;/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::keeper::a_preview_does_not_take_the_place_of_an_app_that_is_down::in_memory -- --exact"
PLACEHOLDER=0
