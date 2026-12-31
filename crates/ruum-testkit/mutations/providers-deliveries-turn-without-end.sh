# A space keeps its turn until nothing of it is due (card PROVSAFE).
DESCRIPTION="the hooks of a slow space hold up the others"
FILE="crates/ruum-core/src/providers/deliveries.rs"
PERL='s/while round\.total\(\) < TURN_LIMIT && begun\.elapsed\(\) < TURN_TIME \{/while round.total() < usize::MAX \&\& begun.elapsed() < TURN_TIME {/'
TESTS="-p ruum-core --lib providers::store::tests::memory_runs::a_slow_space_does_not_hold_up_the_others -- --exact"
PLACEHOLDER=0
