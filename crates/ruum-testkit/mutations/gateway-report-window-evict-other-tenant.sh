# A full report window map (in this process) lets go another tenant's window (Kimi review of
# GW-SHARED, round 3). Security rule: the visitors of one tenant never reset the report limits
# of another tenant.
DESCRIPTION="the in-memory window map evicts another tenant's window"
FILE="crates/ruum-gateway/src/reports/store.rs"
PERL='s/if gone < n && k\.0 == tenant && !keep\.contains\(k\)/if gone < n \&\& !keep.contains(k)/'
TESTS="-p ruum-gateway --lib reports::"
PLACEHOLDER=0
