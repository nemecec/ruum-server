# One tenant may fill the whole shared report window map (card GW-SHARED, migration 0045; Kimi
# review of GW-SHARED, round 3). Security rule: one tenant holds at most its share of the
# windows, so its visitors alone never fill the map for other tenants.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_gateway_report_admit has no per-tenant share of the windows"
FILE="migrations/0076_gateway_report_state_guards.sql"
PERL='s/v_mine \+ v_new - v_tenant_cap/0/'
TESTS="-p ruum-gateway --test report_store_pg"
PLACEHOLDER=0
