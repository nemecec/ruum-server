# An undo that waited does not see what others changed meanwhile.
# Rule: an item that another actor changed later is not reverted (agents/undo.rs).
DESCRIPTION="The undo does not read the journal again after its wait"
FILE="crates/ruum-core/src/agents/undo.rs"
PERL='s/if waited \{/if waited \&\& false {/'
TESTS="-p ruum-core --lib agents::undo::tests::a_change_during_the_wait_of_an_undo_stays"
PLACEHOLDER=0
