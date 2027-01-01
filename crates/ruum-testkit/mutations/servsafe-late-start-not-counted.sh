# Rule: the stop of the server waits for a start of an always-on app that goes on after its turn
# (cards SERVSAFE and LR-5b).
DESCRIPTION="a start of the keeper that outlived its turn is not counted"
FILE="crates/ruum-core/src/apps/keeper.rs"
PERL='s/let _working = working;/drop(working);/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::keeper::the_stop_waits_for_a_start_that_outlived_its_turn -- --exact"
PLACEHOLDER=0
