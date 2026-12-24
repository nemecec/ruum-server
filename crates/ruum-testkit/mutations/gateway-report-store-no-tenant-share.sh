# The shared store gives one tenant every code and session (card GW-SHARED, migration 0045).
# Security rule: a tenant's codes and sessions take at most its share of the map, so one
# tenant's visitors cannot fill it for everybody.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_gateway_report_put ignores the per-tenant share"
FILE="migrations/0087_gateway_report_state_guards.sql"
PERL='s/    if v_mine >= v_tenant_max then/    if false then/'
TESTS="-p ruum-gateway --test report_store_pg"
PLACEHOLDER=0
