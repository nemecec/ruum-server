# An undo starts without the place of its large moves.
# Rule: the limit refuses an undo before its first change, never as a skipped entry (agents/undo.rs).
DESCRIPTION="The undo does not ask for the place of its moves"
FILE="crates/ruum-core/src/agents/undo.rs"
PERL='s/let \(held, waited\) = place_for\(s, ctx, open\)\.await\?;/drop(open); let (held, waited) = (Admission::small(ctx), false);/'
TESTS="-p ruum-core --lib agents::undo::tests::an_undo_waits_for_the_place_of_a_large_move"
PLACEHOLDER=0
