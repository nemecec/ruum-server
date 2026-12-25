# The read skips the transactions that were open at the last read (card GW-FEED).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_gateway_invalidations_read misses a transaction that commits late"
FILE="migrations/0094_gateway_invalidations.sql"
PERL='s/(where g\.txid = any \(array\(select pg_snapshot_xip\(p_after\)\)\))(\)\s+limit p_max \+ 1)/$1 and false$2/'
TESTS="-p ruum-core --lib gateway_invalidations::conformance::in_postgres::commits_in_another_order_are_all_seen -- --exact"
PLACEHOLDER=0
