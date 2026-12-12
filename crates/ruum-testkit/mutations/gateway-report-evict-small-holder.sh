# A full map of report codes or sessions lets go the entries of the tenant that holds the
# fewest (card G-4, Kimi review round 2, finding 2). Security rule: tenant isolation of the
# report limits: the visitors of one tenant cannot push out another tenant's codes and sessions.
DESCRIPTION="a full map of report codes evicts the smallest holder"
FILE="crates/ruum-gateway/src/reports.rs"
PERL='s/\.max_by_key\(\|\(_, h\)\| h\.count\)/.min_by_key(|(_, h)| h.count)/'
TESTS="-p ruum-gateway --lib reports::tests"
PLACEHOLDER=0
