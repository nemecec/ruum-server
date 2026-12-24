# One source has any number of lookups in progress at once (card GATEWAY-LOAD, backlog G1A-3).
# Security rule: a burst is stopped before the first answers come back.
DESCRIPTION="the lookups in progress of one source have no bound"
FILE="crates/ruum-gateway/src/lookup_limits.rs"
PERL='s/let at_once = self\.config\.at_once\(kind\);/let at_once = 1_000_000usize.max(self.config.at_once(kind));/'
TESTS="-p ruum-gateway --lib lookup_limits::"
PLACEHOLDER=0
