# Migration leaves SECURITY DEFINER function ruum_gateway_invalidations_after executable by PUBLIC (card GW-FEED, Rule 8).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_gateway_invalidations_after stays executable by PUBLIC"
FILE="migrations/0094_gateway_invalidations.sql"
PERL='s/revoke all on function ruum_gateway_invalidations_after\(text, text, bigint, integer\) from public;/-- revoke removed/'
TESTS="-p ruum-core --lib gateway_invalidations::conformance::postgres_rls_rights_and_batch_sweep -- --exact"
PLACEHOLDER=0
