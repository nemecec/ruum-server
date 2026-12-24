# The gateway starts without the connections of the report store (card GATEWAY-LOAD, independent Kimi
# review, finding 6). Security rule: as gateway-report-pool-opens-in-flood.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the report store's pool opens no connection at the start"
FILE="crates/ruum-gateway/src/reports/store.rs"
PERL='s/tokio::spawn\(Self::open_connections\(pool\.clone\(\)\)\)/tokio::spawn(async {})/'
TESTS="-p ruum-gateway --test report_store_pg"
PLACEHOLDER=0
