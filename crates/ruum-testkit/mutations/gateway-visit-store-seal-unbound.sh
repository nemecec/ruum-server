# A sealed entry of the shared visit map opens in another visit's row (card REPORT-5, backlog
# T-325). Privacy rule: a payload is bound to its kind, visit and tenant, so an entry moved to
# another visit is never attached to that visit's report.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="the sealed visit entry is not bound to its visit"
FILE="crates/ruum-gateway/src/visit_store.rs"
PERL='s/            hex\(visit\),\n/            { let _ = visit; "" },\n/'
TESTS="-p ruum-gateway --test visit_store_pg"
PLACEHOLDER=0
