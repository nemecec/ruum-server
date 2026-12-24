# A full gateway cache clears all entries at once instead of dropping the oldest entries
# (card GATEWAY-LOAD, backlog G1A-3). Security rule: a burst of new host names, cookies or
# keys never wipes every other tenant's cached entries at once.
DESCRIPTION="LruTtlMap clears all entries when full instead of dropping the oldest"
FILE="crates/ruum-gateway/src/cache.rs"
PERL='s/        while self\.entries\.len\(\) >= self\.max \{/        if self.entries.len() >= self.max { self.entries.clear(); self.order.clear(); }\n        while self.entries.len() >= self.max {/'
TESTS="-p ruum-gateway --lib cache::"
PLACEHOLDER=0
