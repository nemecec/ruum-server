# The wait for the first health result does not count the time that the start took (review of card
# APP-KEYS): the flight reaches its limit, its visitors get "not running" and the instance is lost.
DESCRIPTION="the health wait of a slow start runs past the flight's limit"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/if tokio::time::Instant::now\(\) >= warm_by \{/if tokio::time::Instant::now() >= warm_by + FLIGHT_LIMIT {/'
TESTS="-p ruum-core --lib a_slow_start_and_a_slow_health_check_are_never_not_running"
PLACEHOLDER=0
