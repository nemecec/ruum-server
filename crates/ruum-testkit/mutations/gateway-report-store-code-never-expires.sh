# The shared store hands out an expired handoff code (card GW-SHARED, migration 0044).
# Security rule: gateway.openapi.yaml createReportSession: a code works once, within 60 s.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_gateway_report_take returns an expired code"
FILE="migrations/0044_gateway_report_state.sql"
PERL='s/select g\.tenant_id, g\.payload from gone g where g\.expires_at > clock_timestamp\(\);/select g.tenant_id, g.payload from gone g where true;/'
TESTS="-p ruum-gateway --test report_store_pg"
PLACEHOLDER=0
