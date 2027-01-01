# Rule: the stop of the runtime API waits for the deliveries of events that run (cards SERVSAFE and R-6c).
DESCRIPTION="the stop of the runtime API does not wait for a delivery of an event"
FILE="crates/ruum-runtime-api/src/main.rs"
PERL='s/Some\(d\) => tokio::time::timeout\(STOP_DRAIN, d\.idle\(\)\)\.await\.is_ok\(\)/Some(_) => true/'
TESTS="-p ruum-runtime-api --test stop the_process_ends_after_the_event_that_it_delivers -- --exact"
PLACEHOLDER=0
