# A full shared report window map lets go another tenant's window (card GW-SHARED, migration
# 0045; Kimi review of GW-SHARED, round 3). Security rule: the visitors of one tenant never
# reset the report limits of another tenant, on any gateway replica.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_gateway_report_admit evicts another tenant's window from a full map"
FILE="migrations/0087_gateway_report_state_guards.sql"
PERL='s/where o\.map = m and o\.tenant_id = p_tenant\n/where o.map = m\n/'
TESTS="-p ruum-gateway --test report_store_pg"
PLACEHOLDER=0
