# A status call that the runtime never answers holds the wait for the first health result (Kimi
# review of card APP-KEYS): the flight reaches its limit and its visitors get "not running".
DESCRIPTION="a runtime that stops answering during the health wait ends the flight as not running"
FILE="crates/ruum-core/src/apps/sandboxes.rs"
PERL='s/timeout_at\(warm_by, poll\)/timeout_at(warm_by + FLIGHT_LIMIT, poll)/'
TESTS="-p ruum-core --lib a_slow_start_and_a_slow_health_check_are_never_not_running"
PLACEHOLDER=0
