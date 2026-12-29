# A WebSocket that the app accepts late opens before anybody asks again (card LR-3). Security rule: a
# removed right gets nothing of the app.
DESCRIPTION="a late WebSocket is not rechecked before it opens"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/if first <= tokio::time::Instant::now\(\) \{/if !upgraded \&\& first <= tokio::time::Instant::now() {/'
TESTS="-p ruum-gateway --test long_answers_and_close_codes a_late_websocket_is_checked_before_it_opens -- --exact"
PLACEHOLDER=0
