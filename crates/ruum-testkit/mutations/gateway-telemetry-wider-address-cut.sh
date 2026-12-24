# The gateway cuts every run in which the core's wider scanner finds an address (card TELE-KEEP).
# Security rule: the core looks for secrets after the gateway, so the gateway must not split a
# secret that was whole before.
DESCRIPTION="the gateway cuts addresses that only the core finds"
FILE="crates/ruum-gateway/src/telemetry.rs"
PERL='s/looks_like_ipv6\(cand, prev, next\) && holds_address\(run\)/(looks_like_ipv6(cand, prev, next) || true) \&\& holds_address(run)/'
TESTS="-p ruum-gateway --lib telemetry::tests::an_address_that_only_the_core_finds_never_splits_a_secret -- --exact"
PLACEHOLDER=0
