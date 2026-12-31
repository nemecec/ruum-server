# A slow start does not hold the turn of another app (card LR-5b).
DESCRIPTION="a start keeps its turn until it ends"
FILE="crates/ruum-core/src/apps/keeper.rs"
PERL='s/tokio::time::timeout\(self\.settings\.turn, start\)\.await/start.await/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::keeper::slow_starts_do_not_hold_the_turns_of_others -- --exact"
PLACEHOLDER=0
