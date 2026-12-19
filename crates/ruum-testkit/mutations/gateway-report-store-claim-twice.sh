# A report session can be claimed for a filing twice (card GW-SHARED, migration 0045; Kimi
# review of GW-SHARED, finding 1). Rule: gateway.openapi.yaml createAppReport: a filed report
# ends its session; a session files one report, on any gateway replica.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_gateway_report_claim claims a session that is already being filed"
FILE="migrations/0045_gateway_report_state.sql"
PERL='s/(set filing = true\n        where p\.key = p_key and p\.kind = \x27session\x27 and p\.expires_at > clock_timestamp\(\))\n          and not p\.filing;/$1;/'
TESTS="-p ruum-gateway --test report_store_pg"
PLACEHOLDER=0
