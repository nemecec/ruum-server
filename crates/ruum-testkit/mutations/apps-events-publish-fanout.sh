# One publish goes to a bounded number of subscriptions, or to nobody (card R-6b3).
DESCRIPTION="one publish goes to any number of subscriptions"
FILE="crates/ruum-core/src/apps/events/postgres.rs"
PERL='s/if subs\.len\(\) > limits\.fanout as usize \{/if false {/'
TESTS="-p ruum-core --lib apps::events::conformance::postgres_store::fan_out -- --exact"
PLACEHOLDER=0
