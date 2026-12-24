# The proxy retries a POST request after a kept connection closes before answering (card
# GATEWAY-LOAD, backlog T-101). Security/safety rule: a request with side effects is never
# sent twice.
DESCRIPTION="proxy retries POST after a closed upstream connection"
FILE="crates/ruum-gateway/src/proxy.rs"
PERL='s/matches!\(\*method, Method::GET \| Method::HEAD \| Method::OPTIONS\)/matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS | Method::POST)/'
TESTS="-p ruum-gateway --lib --test gateway_load"
PLACEHOLDER=0
