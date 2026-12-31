# At most five starts at a time in a process (card LR-5a).
DESCRIPTION="the keeper starts every app at once"
FILE="crates/ruum-core/src/apps/keeper.rs"
PERL='s/Semaphore::new\(settings\.starts\)/Semaphore::new(1000)/'
TESTS="-p ruum-core --lib apps::sandboxes::tests::keeper::at_most_five_start_at_a_time -- --exact"
PLACEHOLDER=0
