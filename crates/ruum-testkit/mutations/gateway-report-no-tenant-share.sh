# One tenant's report codes and sessions may take the whole map (card G-4, review finding 2).
# Security rule: tenant isolation of the report limits: a tenant holds at most its share.
DESCRIPTION="a tenant's report codes have no share limit"
FILE="crates/ruum-gateway/src/reports/store.rs"
PERL='s/\.map_or\(0, \|h\| h\.count\) >= tenant_max\.max\(1\)/.map_or(0, |h| h.count) >= usize::MAX/'
TESTS="-p ruum-gateway --lib reports::"
PLACEHOLDER=0
