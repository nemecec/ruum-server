# The app hears of a folder that is not in the bound one any more (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="the app hears of a folder that is not in the bound one any more"
FILE="crates/ruum-core/src/journal/feed.rs"
PERL='s/ \|\| !memo\.inside\(parent, folder\)\.await\?//'
TESTS="-p ruum-core --lib apps::bindings::tests::nodes::a_file_that_left_is_gone_also_when_the_app_sees_its_new_place -- --exact"
PLACEHOLDER=0
