# Postgres invalidations query ignores in-flight transactions in the snapshot, skipping out-of-order commits (card GW-FEED, Rule 2).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_gateway_invalidations_after skips transactions that commit out of order"
FILE="migrations/0094_gateway_invalidations.sql"
PERL='s/where g\.txid >= v_xmin\n           and not pg_visible_in_snapshot\(g\.txid, v_snap\)/where g.txid >= pg_snapshot_xmax(v_snap)/'
TESTS="-p ruum-core --lib gateway_invalidations::conformance::postgres_out_of_order_commits_never_skip_smaller_seq -- --exact"
PLACEHOLDER=0
