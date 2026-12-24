# The report state functions wait without a bound for their advisory lock (review of
# GW-SHARED, finding 1). Security rule: a flood of one tenant's handoffs never holds the
# gateway's database connections, which every tenant's app requests need.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_gateway_report_put and _admit wait for their lock without a timeout"
FILE="migrations/0087_gateway_report_state_guards.sql"
PERL='s/^set lock_timeout = .2s.$/set lock_timeout = 0/mg'
TESTS="-p ruum-gateway --test report_store_pg"
PLACEHOLDER=0
