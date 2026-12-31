# Rule: a MOVE with a condition on its source compares it before anything changes.
DESCRIPTION="a conditional MOVE saves the destination before it compares the source"
FILE="crates/ruum-webdav/src/ops.rs"
PERL='s/let trashed = if is_move && needs\.target \{/let trashed = if is_move \&\& needs.target \&\& false {/'
TESTS="-p ruum-webdav --test dav a_conditional_move_changes_nothing_when_the_source_changed -- --exact"
PLACEHOLDER=0
