# Everybody may read the changes of all workspaces (card GW-FEED).
# Needs DATABASE_URL (eval "$(scripts/dev.sh env)").
DESCRIPTION="ruum_gateway_invalidations_read stays executable by PUBLIC"
FILE="migrations/0094_gateway_invalidations.sql"
PERL='s/revoke all on function ruum_gateway_invalidations_read\(pg_snapshot, integer, integer\) from public;/-- revoke removed/'
TESTS="-p ruum-core --lib gateway_invalidations::conformance::postgres_rights_and_a_clock_that_goes_back -- --exact"
PLACEHOLDER=0
