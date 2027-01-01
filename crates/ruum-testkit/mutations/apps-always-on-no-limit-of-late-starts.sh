# Starts that lost their turn are bounded too (card ALWAYSON2).
DESCRIPTION="any number of slow starts go on at the same time"
FILE="crates/ruum-core/src/apps/keeper.rs"
PERL='s/Semaphore::new\(settings\.together\)/Semaphore::new(1000)/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::keeper::slow_starts_are_bounded_also_without_a_turn -- --exact"
PLACEHOLDER=0
