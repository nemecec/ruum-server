# The internal gateway holds a call past its deadline while the called app wakes (card
# INT-COLD). Rule: a wake past the call's deadline gives the caller the clear 503 at the
# deadline, never an unbounded wait.
DESCRIPTION="internal gateway holds a call past its deadline while the called app wakes"
FILE="crates/ruum-runtime-api/src/internal.rs"
PERL='s/if tokio::time::Instant::now\(\) \+ pause >= started \+ deadline \{/if false {/'
TESTS="-p ruum-runtime-api --test t6_world cold::a_wake_past_the_deadline_fails_cleanly -- --exact"
PLACEHOLDER=0
