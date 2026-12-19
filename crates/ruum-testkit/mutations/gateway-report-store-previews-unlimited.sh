# The shared store counts previews of a report session without a limit (card GW-SHARED,
# migration 0044). Rule: previews per report session are limited (previews_per_session) on
# all gateway replicas together.
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_gateway_report_preview ignores the preview limit"
FILE="migrations/0044_gateway_report_state.sql"
PERL='s/          and p\.previews < p_max;/          ;/'
TESTS="-p ruum-gateway --test report_store_pg"
PLACEHOLDER=0
