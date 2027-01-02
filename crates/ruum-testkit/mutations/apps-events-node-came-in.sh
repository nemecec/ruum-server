# A folder that came in later tells what left it before (card R-6e; section 22 of docs/design-proposals/2026-12-22-app-events.md).
DESCRIPTION="a folder that came in later tells what left it before"
FILE="crates/ruum-core/src/journal/feed.rs"
PERL='s/Ok\(chain\.last\(\) == Some\(&folder\)\)/Ok(chain.len() < usize::MAX)/'
TESTS="-p ruum-core --lib apps::bindings::tests::nodes::a_folder_that_came_in_later_tells_nothing_of_what_left_it -- --exact"
PLACEHOLDER=0
