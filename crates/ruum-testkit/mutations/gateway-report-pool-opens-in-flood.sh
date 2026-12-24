# The report store opens its database connections when it needs them (card GATEWAY-LOAD). Security
# rule: a flood of one workspace that keeps the gateway busy never stops the reports of another; a
# new connection takes longer than the pool waits while the gateway is busy.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the report store keeps no open connections"
FILE="crates/ruum-gateway/src/reports/store.rs"
PERL='s/\n            \.min_connections\(REPORT_POOL_SIZE\)//'
TESTS="-p ruum-gateway --test report_store_pg"
PLACEHOLDER=0
