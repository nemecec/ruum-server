# Rule: undoAgent checks the caller's current view access on each entry's node before reporting
# later edits by other actors.
DESCRIPTION="undoAgent skips the caller view check before checking for later changes"
FILE="crates/ruum-core/src/agents/undo.rs"
PERL='s/let can_view = e\.node_id\.is_none_or\(\|n\| visible_nodes\.contains\(&n\)\);/let can_view = { let _ = &visible_nodes; true };/'
TESTS="-p ruum-core --lib agents::undo::tests::undo_skips_unreadable_nodes_as_permission_denied -- --exact"
PLACEHOLDER=0
