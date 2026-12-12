# One tenant's report codes and sessions may take the whole map (card G-4, review finding 2).
# Security rule: tenant isolation of the report limits: a tenant holds at most its share.
DESCRIPTION="a tenant's report codes have no share limit"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/\.unwrap_or\(0\) >= tenant_max\.max\(1\)/.unwrap_or(0) >= usize::MAX/'
TESTS="-p ruum-gateway --lib reports::tests"
PLACEHOLDER=0
